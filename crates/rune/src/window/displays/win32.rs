//! Hears Windows' display-change broadcasts (`WM_DISPLAYCHANGE`, `WM_DPICHANGED`,
//! `WM_SETTINGCHANGE`) even when the app has no open visible window. The hidden top-level window
//! that hears a logoff (`quit/win32.rs`) gets them as well, and passes them on.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use rune_win32::Win32::Foundation::{LPARAM, WPARAM};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    SPI_SETWORKAREA, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE,
};

use crate::runtime::Waker;

struct Watcher {
    queued: Arc<AtomicBool>,
    wake: Waker,
}

thread_local! {
    static WATCHER: RefCell<Option<Watcher>> = const { RefCell::new(None) };
}

/// The UI thread's watch for display arrival, removal, geometry, and DPI broadcasts.
pub(super) struct Win32DisplayWatch {
    queued: Arc<AtomicBool>,
}

impl Win32DisplayWatch {
    pub(super) fn new(wake: Waker) -> Option<Self> {
        if crate::quit::hidden_window().is_null() {
            return None;
        }
        let queued = Arc::new(AtomicBool::new(false));
        WATCHER.set(Some(Watcher { queued: queued.clone(), wake }));
        Some(Self { queued })
    }

    /// Clears the coalescing flag before reading the refreshed display list so any change
    /// arriving during refresh queues a follow-up wake.
    pub(super) fn clear_queued(&self) {
        self.queued.store(false, Ordering::Release);
    }

    #[cfg(test)]
    pub(super) fn hwnd(&self) -> rune_win32::Win32::Foundation::HWND {
        crate::quit::hidden_window()
    }
}

impl Drop for Win32DisplayWatch {
    fn drop(&mut self) {
        // The thread may be on its way out, with its locals gone. A watch that took this one's place
        // stays.
        WATCHER
            .try_with(|watcher| {
                watcher.borrow_mut().take_if(|watcher| Arc::ptr_eq(&watcher.queued, &self.queued));
            })
            .ok();
    }
}

fn should_notify_setting_change(wparam: WPARAM, lparam: LPARAM) -> bool {
    wparam == SPI_SETWORKAREA as WPARAM || (wparam == 0 && lparam == 0)
}

/// Wakes the loop if a message of the hidden window says that the displays changed.
pub(crate) fn heard(message: u32, wparam: WPARAM, lparam: LPARAM) {
    let changed = match message {
        WM_DISPLAYCHANGE | WM_DPICHANGED => true,
        WM_SETTINGCHANGE => should_notify_setting_change(wparam, lparam),
        _ => false,
    };
    if !changed {
        return;
    }
    WATCHER.with_borrow(|watcher| {
        if let Some(watcher) = watcher && !watcher.queued.swap(true, Ordering::AcqRel) {
            (watcher.wake)();
        }
    });
}
