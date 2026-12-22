//! Text input for windows born without it.
//!
//! Windows makes a hidden input window for every thread that has a window, and loads `msctf.dll` for
//! it, unless the class of each of its windows refuses text input (`CS_IME`). The engine's helper
//! windows and a window without a frame are of such classes. The latter gets text input, as any other
//! window has it, once [`Ime`](crate::event::Ime) is first allowed on it.

use std::cell::Cell;
use std::ptr;

use rune_win32::Win32::Foundation::{HWND, LPARAM};
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::Input::Ime::{IACE_CHILDREN, ImmAssociateContextEx, ImmGetDefaultIMEWnd};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CS_IME, CreateWindowExW, DefWindowProcW, EnumThreadWindows, GCL_STYLE, GCW_ATOM,
    GetClassLongW, RegisterClassExW, SetClassLongW, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use rune_win32::core::BOOL;

use super::super::{get_instance_handle, ignore};

thread_local! {
    /// The thread's input window, asked for at last, is made along with this one and by its class.
    static HOST: Cell<HWND> = const { Cell::new(ptr::null_mut()) };
}

/// Whether the class of `hwnd` refuses text input: no input context is ever used with the window.
pub(crate) fn refused(hwnd: HWND) -> bool {
    // SAFETY: reads the class style of a window; 0 when `hwnd` is none.
    !hwnd.is_null() && unsafe { GetClassLongW(hwnd, GCL_STYLE) } & CS_IME != 0
}

/// Ends the refusal: `hwnd` and the other windows of its class are as windows of any class are born,
/// on a thread with an input window and with no input context until text input is allowed on them.
/// For a window with a frame at once: a window without one may have registered the class for itself.
///
/// # Safety
/// Must be called on the thread owning `hwnd`.
pub(crate) unsafe fn give(hwnd: HWND) {
    // SAFETY: `hwnd` is a live window of this thread; only the refusal leaves the class style.
    unsafe {
        let style = GetClassLongW(hwnd, GCL_STYLE);
        ignore(SetClassLongW(hwnd, GCL_STYLE, (style & !CS_IME) as i32));
        if ImmGetDefaultIMEWnd(hwnd).is_null() && HOST.get().is_null() {
            HOST.set(make_host());
        }
        ignore(EnumThreadWindows(GetCurrentThreadId(), Some(leave_without_context), hwnd as LPARAM));
    }
}

/// Text input on `hwnd`, a window of this thread, for a host that reads it there itself: with no
/// [`Ime`](crate::event::Ime) events (`platform::windows::allow_text_input`).
pub(crate) fn allow_for_host(hwnd: isize) {
    if super::super::hooks::is_rune_hwnd(hwnd) {
        // SAFETY: a live window of this thread.
        unsafe { super::ImeContext::set_ime_allowed(hwnd as HWND, true) };
    }
}

/// Takes the input context off `hwnd` if it is of the same class as `like`.
unsafe extern "system" fn leave_without_context(hwnd: HWND, like: LPARAM) -> BOOL {
    let like = ptr::with_exposed_provenance_mut(like as usize);
    // SAFETY: both are live windows of this thread while `EnumThreadWindows` runs.
    unsafe {
        if GetClassLongW(hwnd, GCW_ATOM) == GetClassLongW(like, GCW_ATOM) {
            ignore(ImmAssociateContextEx(hwnd, ptr::null_mut(), IACE_CHILDREN));
        }
    }
    1
}

/// Creates a hidden window whose class takes text input, which has Windows make the thread's input
/// window. It lives as long as the thread: the input window goes with the last one that wants it.
unsafe fn make_host() -> HWND {
    let class = crate::platform::windows::class_name_wide("RuneTextInput", "TextInput");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(DefWindowProcW),
        hInstance: get_instance_handle(),
        lpszClassName: class.as_ptr(),
        ..Default::default()
    };
    // SAFETY: `class` is NUL-terminated and outlives both calls; a second registration does nothing.
    unsafe {
        ignore(RegisterClassExW(&wc));
        CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, class.as_ptr(), ptr::null(), WS_POPUP,
            0, 0, 0, 0, ptr::null_mut(), ptr::null_mut(), get_instance_handle(), ptr::null(),
        )
    }
}
