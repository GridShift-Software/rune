#![allow(unsafe_code)]

use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

use rune_win32::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
    RegisterClassW, WNDCLASSW,
};

use super::{modal_turns, start, turn};

unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: plain default window procedure for a test message-only window.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

fn message_window() -> HWND {
    let class = rune_win32::core::w!("RuneModalTurnsTest");
    // SAFETY: registers a simple message-only window class on this thread and creates one window.
    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            lpfnWndProc: Some(test_wndproc),
            hInstance: instance,
            lpszClassName: class,
            ..std::mem::zeroed()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            0, class, std::ptr::null(), 0, 0, 0, 0, 0,
            HWND_MESSAGE, std::ptr::null_mut(), instance, std::ptr::null(),
        );
        assert!(!hwnd.is_null(), "CreateWindowExW failed");
        hwnd
    }
}

#[test]
fn modal_turn_trampoline_blocks_reentrancy_and_keeps_outer_timer_alive() {
    let hwnd = message_window();

    // 1. Re-entrancy: a turn callback firing while a turn is already on the stack must be ignored
    //    (and must not panic if `start` is called or if `turn` re-enters).
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_inner = calls.clone();
    let raw_hwnd = hwnd as usize;
    start(Arc::new(move || {
        let n = calls_inner.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            // Simulate a nested WM_TIMER firing `turn` while the first turn is still running.
            // SAFETY: invoking the Win32 TIMERPROC with benign test arguments on this thread.
            unsafe { turn(raw_hwnd as HWND, 0, 0, 0); }
        }
    }));
    // SAFETY: invoking the Win32 TIMERPROC on this thread.
    unsafe { turn(hwnd, 0, 0, 0); }
    assert_eq!(calls.load(Ordering::SeqCst), 1, "re-entrant timer trampoline must not nest");

    // 2. Nested guards on the same HWND: dropping the inner one must not kill the outer timer.
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_inner = fired.clone();
    start(Arc::new(move || { fired_inner.fetch_add(1, Ordering::SeqCst); }));
    let outer = modal_turns(hwnd as isize);
    let inner = modal_turns(hwnd as isize);
    assert_ne!(outer.id, inner.id, "nested guards must use distinct timer ids");
    drop(inner);

    while fired.load(Ordering::SeqCst) == 0 {
        // SAFETY: blocks on this thread's test window until its live outer WM_TIMER arrives.
        unsafe {
            let mut msg: MSG = std::mem::zeroed();
            if GetMessageW(&mut msg, hwnd, 0, 0) <= 0 {
                break;
            }
            DispatchMessageW(&msg);
        }
    }
    let count = fired.load(Ordering::SeqCst);
    drop(outer);
    // SAFETY: destroys the message-only window created in this test.
    unsafe { DestroyWindow(hwnd); }
    assert!(count > 0, "dropping an inner guard must not kill the outer modal timer");
}

/// Dropping a guard whose window went away meanwhile, or that never had one, touches no dead handle.
#[test]
fn a_guard_outlives_its_window() {
    let hwnd = message_window();
    let guard = modal_turns(hwnd as isize);
    assert!(guard.armed);
    // SAFETY: destroys the message-only window created above.
    unsafe { DestroyWindow(hwnd); }
    drop(guard);
    assert!(!modal_turns(hwnd as isize).armed);
    assert!(!modal_turns(0).armed);
}
