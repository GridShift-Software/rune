//! The event loop's idle turn while a modal loop of Windows runs, a menu's or a drag's. Such a loop
//! hands the window's paints and wakes to winit as usual. winit's idle turn (`AboutToWait`, resting
//! timers) runs only between its own message loops, so a timer asks for it meanwhile.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::sync::atomic::{AtomicUsize, Ordering};

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::WindowsAndMessaging::{IsWindow, KillTimer, SetTimer};

use crate::runtime::Waker;

/// Each guard gets a timer id of its own, so nested loops never cancel each other's timer.
static NEXT_TIMER: AtomicUsize = AtomicUsize::new(0x5255_4e50);
/// Windows counts a window's timers in ticks of 15.6 ms. 15 is one tick, so 64 turns a second. 16
/// often takes two: 40 a second.
const TURN_MS: u32 = 15;

thread_local! {
    static TURN: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static IN_TURN: Cell<bool> = const { Cell::new(false) };
}

/// The event loop starts on this thread. `turn` runs its idle turn.
pub(crate) fn start(turn: Waker) {
    TURN.with(|t| *t.borrow_mut() = Some(turn));
}

struct Reset;

impl Drop for Reset {
    fn drop(&mut self) { IN_TURN.set(false); }
}

unsafe extern "system" fn turn(_: HWND, _: u32, _: usize, _: u32) {
    if IN_TURN.replace(true) {
        return;
    }
    let _reset = Reset;
    // Cloned, so that the borrow is over before user code runs.
    let waker = TURN.with(|t| t.borrow().clone());
    if let Some(waker) = waker {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| waker())).ok();
    }
}

/// Asks for the event loop's idle turn 64 times a second until it drops. See [`modal_turns`].
#[must_use = "the turns end when this drops"]
#[derive(Debug)]
pub struct ModalTurns {
    hwnd: HWND,
    id: usize,
    armed: bool,
}

/// Keeps Rune drawing while the app runs a modal loop of its own: `TrackPopupMenuEx`, or
/// `DoDragDrop` once the pointer has moved. Such a loop dispatches messages, but overlays are drawn
/// and timers resume in the event loop's idle turn, which it never reaches. Hold the returned value
/// around the call. [`Tx::popup_menu`](crate::Tx::popup_menu) and Rune's other menus need no help.
///
/// `window` is a live window (`HWND`) of the thread that runs Rune's event loop. Start the modal
/// loop from a window procedure of the app's own, for a message posted to it, say. One that starts
/// inside a Rune handler holds every event back until it ends.
pub fn modal_turns(window: isize) -> ModalTurns {
    let hwnd = window as HWND;
    let id = NEXT_TIMER.fetch_add(1, Ordering::Relaxed);
    // SAFETY: a timer on this thread's live window, killed when the guard drops.
    let armed = unsafe { IsWindow(hwnd) != 0 && SetTimer(hwnd, id, TURN_MS, Some(turn)) != 0 };
    ModalTurns { hwnd, id, armed }
}

impl Drop for ModalTurns {
    fn drop(&mut self) {
        // SAFETY: `IsWindow` safely validates `self.hwnd` on this thread before killing the timer.
        if self.armed && unsafe { IsWindow(self.hwnd) != 0 } {
            // SAFETY: `self.hwnd` was just confirmed live and `self.id` is the timer armed on it.
            unsafe { KillTimer(self.hwnd, self.id) };
        }
    }
}

#[cfg(test)]
#[path = "modal_turns_tests.rs"]
mod tests;
