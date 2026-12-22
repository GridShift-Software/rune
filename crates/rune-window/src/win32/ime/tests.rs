//! Deterministic live-HWND regression tests for Win32 IME disable teardown and subsequent bare
//! `WM_CHAR` / split UTF-16 surrogate delivery.

use std::cell::{Cell, RefCell};
use std::ptr;
use std::rc::Rc;
use std::sync::Arc;

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::System::Threading::GetCurrentThreadId;
use rune_win32::Win32::UI::Input::Ime::{ImmGetContext, ImmGetDefaultIMEWnd, ImmReleaseContext};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CS_IME, DestroyWindow, DispatchMessageW, GCL_STYLE, GetClassLongW, GetSystemMetrics, MSG,
    PM_REMOVE, PeekMessageW, SM_IMMENABLED, SendMessageW, TranslateMessage, WM_CHAR,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION,
};

use crate::backend::WindowBackend;
use crate::event::{ElementState, Ime, WindowEvent};
use crate::keyboard::{Key, SmolStr};
use crate::platform::windows::{CreatedStyles, WindowAttributesExtWindows};
use crate::window::WindowAttributes;

use super::super::event_loop::{
    EventLoopRunner, InternalEvent, Win32ActiveLoop, close_exec_queue, create_event_target_window,
    insert_event_target_window_data, new_exec_queue,
};
use super::super::hooks::with_live_window;
use super::super::ignore;
use super::super::state::ImeState;
use super::super::window::Win32Window;

struct ImeTestLoop {
    active: Win32ActiveLoop,
    hwnds: Vec<HWND>,
}

impl ImeTestLoop {
    fn new() -> Self {
        // SAFETY: `GetCurrentThreadId` takes no arguments.
        let thread_id = unsafe { GetCurrentThreadId() };
        let thread_msg_target = create_event_target_window();
        let runner_shared = Rc::new(EventLoopRunner::new());
        let exec_tasks = new_exec_queue();
        insert_event_target_window_data(
            thread_msg_target,
            Rc::clone(&runner_shared),
            Arc::clone(&exec_tasks),
        );
        let active = Win32ActiveLoop { thread_id, thread_msg_target, runner_shared, exec_tasks };
        Self { active, hwnds: Vec::new() }
    }

    fn create_window(&mut self) -> Win32Window {
        self.create_window_with(WindowAttributes::default().with_visible(false).with_active(false))
    }

    fn create_window_with(&mut self, attributes: WindowAttributes) -> Win32Window {
        let win = Win32Window::new(&self.active, attributes)
            .expect("live Win32 test window creation failed");
        self.hwnds.push(win.hwnd());
        win
    }

    fn pump_messages(&self) {
        let mut msg = MSG::default();
        // SAFETY: drains all currently queued messages on this test thread without blocking.
        unsafe {
            while PeekMessageW(&mut msg, ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                ignore(TranslateMessage(&msg));
                DispatchMessageW(&msg);
            }
        }
    }
}

impl Drop for ImeTestLoop {
    fn drop(&mut self) {
        self.pump_messages();
        close_exec_queue(&self.active.exec_tasks);
        for hwnd in self.hwnds.drain(..) {
            // SAFETY: destroys any live test HWND owned by this thread.
            ignore(unsafe { DestroyWindow(hwnd) });
        }
        // SAFETY: destroys the isolated helper target HWND owned by this thread.
        ignore(unsafe { DestroyWindow(self.active.thread_msg_target) });
        self.pump_messages();
    }
}

struct HandlerGuard<'a>(&'a EventLoopRunner);
impl Drop for HandlerGuard<'_> {
    fn drop(&mut self) {
        self.0.clear_event_handler();
    }
}

#[test]
fn a_window_without_a_frame_gets_text_input_once_it_is_allowed() {
    // SAFETY: standard Win32 metric query.
    if unsafe { GetSystemMetrics(SM_IMMENABLED) } == 0 {
        return;
    }
    let mut lp = ImeTestLoop::new();
    let win = lp.create_window_with(
        WindowAttributes::default()
            .with_visible(false)
            .with_decorations(false)
            .with_class_name("RuneLateTextInput")
            .with_created_styles(CreatedStyles {
                tool_window: true,
                no_activate: true,
                layered: true,
                click_through: false,
            }),
    );
    let hwnd = win.hwnd();
    // The class refuses text input, the thread has its input window, the window has a context.
    let look = || {
        // SAFETY: reads a live window of this thread and releases the context it took.
        unsafe {
            let context = ImmGetContext(hwnd);
            if !context.is_null() {
                ignore(ImmReleaseContext(hwnd, context));
            }
            let refused = GetClassLongW(hwnd, GCL_STYLE) & CS_IME != 0;
            (refused, !ImmGetDefaultIMEWnd(hwnd).is_null(), !context.is_null())
        }
    };
    win.set_ime_allowed(false);
    let (refused, input_window, _) = look();
    assert!(refused && !input_window, "nobody types into it, so Windows makes no input window");
    win.set_ime_allowed(true);
    assert_eq!(look(), (false, true, true));
    win.set_ime_allowed(false);
    assert_eq!(look(), (false, true, false));
    win.set_ime_allowed(true);
    assert_eq!(look(), (false, true, true), "from then on as in any other window");
}

#[test]
fn a_host_that_reads_text_itself_gets_a_context_without_ime_events() {
    // SAFETY: standard Win32 metric query.
    if unsafe { GetSystemMetrics(SM_IMMENABLED) } == 0 {
        return;
    }
    let mut lp = ImeTestLoop::new();
    let win = lp.create_window_with(
        WindowAttributes::default()
            .with_visible(false)
            .with_decorations(false)
            .with_class_name("RuneHostTextInput")
            .with_created_styles(CreatedStyles {
                tool_window: true,
                no_activate: true,
                layered: true,
                click_through: false,
            }),
    );
    let hwnd = win.hwnd();
    crate::platform::windows::allow_text_input(hwnd as isize);
    // SAFETY: reads a live window of this thread and releases the context it took.
    unsafe {
        assert_eq!(GetClassLongW(hwnd, GCL_STYLE) & CS_IME, 0);
        let context = ImmGetContext(hwnd);
        assert!(!context.is_null());
        ignore(ImmReleaseContext(hwnd, context));
    }
    crate::platform::windows::allow_text_input(0);
}

#[test]
fn a_window_with_a_frame_takes_text_whatever_registered_its_class() {
    // SAFETY: standard Win32 metric query.
    if unsafe { GetSystemMetrics(SM_IMMENABLED) } == 0 {
        return;
    }
    let mut lp = ImeTestLoop::new();
    let of_class = || WindowAttributes::default().with_visible(false).with_class_name("RuneSharedClass");
    let bare = lp.create_window_with(of_class().with_decorations(false).with_created_styles(CreatedStyles {
        tool_window: true,
        no_activate: true,
        layered: true,
        click_through: false,
    }));
    let has_context = |hwnd| {
        // SAFETY: reads a live window of this thread and releases the context it took.
        unsafe {
            let context = ImmGetContext(hwnd);
            if !context.is_null() {
                ignore(ImmReleaseContext(hwnd, context));
            }
            !context.is_null()
        }
    };
    let framed = lp.create_window_with(of_class());
    // SAFETY: reads a live window of this thread.
    assert!(!unsafe { ImmGetDefaultIMEWnd(framed.hwnd()) }.is_null());
    framed.set_ime_allowed(true);
    assert!(has_context(framed.hwnd()) && !has_context(bare.hwnd()), "the other never asked");
}

#[test]
fn set_ime_allowed_false_from_enabled_and_preedit_resets_state_and_allows_bare_char() {
    let mut lp = ImeTestLoop::new();
    let win = lp.create_window();
    let hwnd = win.hwnd();
    lp.pump_messages();
    lp.active.runner_shared.reset_runner();

    let ime_events = RefCell::new(Vec::<Ime>::new());
    let key_events = RefCell::new(Vec::<(ElementState, Key, Option<String>)>::new());
    let all_unlocked = Cell::new(true);
    let _guard = HandlerGuard(&lp.active.runner_shared);
    // SAFETY: `_guard` clears the handler before any borrowed local drops.
    unsafe {
        lp.active.runner_shared.set_event_handler(|event| {
            if let InternalEvent::WindowEvent { event, .. } = event {
                match event {
                    WindowEvent::Ime(ime) => {
                        let unlocked = with_live_window(hwnd as isize, |wd| {
                            wd.window_state.try_lock().is_ok()
                        })
                        .unwrap_or(false);
                        if !unlocked {
                            all_unlocked.set(false);
                        }
                        ime_events.borrow_mut().push(ime);
                    }
                    WindowEvent::KeyboardInput { event, .. } => {
                        key_events.borrow_mut().push((
                            event.state,
                            event.logical_key,
                            event.text.map(|s| s.as_str().to_owned()),
                        ));
                    }
                    _ => {}
                }
            }
        });
    }

    // Disabling from `ImeState::Enabled` emits `Ime::Disabled` once and resets `ime_state`.
    win.set_ime_allowed(true);
    // SAFETY: dispatches `WM_IME_STARTCOMPOSITION` with scalar `(0, 0)` on this thread's live HWND.
    ignore(unsafe { SendMessageW(hwnd, WM_IME_STARTCOMPOSITION, 0, 0) });
    assert_eq!(win.window_state_lock().ime_state, ImeState::Enabled);
    ime_events.borrow_mut().clear();

    win.set_ime_allowed(false);
    assert!(!win.window_state_lock().ime_allowed);
    assert_eq!(win.window_state_lock().ime_state, ImeState::Disabled);
    assert_eq!(ime_events.borrow().as_slice(), [Ime::Disabled]);

    // Repeat disable and late `WM_IME_ENDCOMPOSITION` emit no duplicate `Ime::Disabled`.
    ime_events.borrow_mut().clear();
    win.set_ime_allowed(false);
    // SAFETY: dispatches `WM_IME_ENDCOMPOSITION` with scalar `(0, 0)` on this thread's live HWND.
    ignore(unsafe { SendMessageW(hwnd, WM_IME_ENDCOMPOSITION, 0, 0) });
    assert!(ime_events.borrow().is_empty());

    // Disabling from `ImeState::Preedit` emits `[Preedit("", None), Disabled]` and unblocks bare
    // `WM_CHAR` delivery (including split UTF-16 emoji surrogate pairs).
    win.set_ime_allowed(true);
    win.window_state_lock().ime_state = ImeState::Preedit;
    key_events.borrow_mut().clear();
    // SAFETY: dispatches bare `WM_CHAR` with scalar `(code_unit, repeat=1)` on this thread's HWND.
    ignore(unsafe { SendMessageW(hwnd, WM_CHAR, 'x' as usize, 1) });
    assert!(
        key_events.borrow().is_empty(),
        "bare WM_CHAR must stay suppressed while IME is in Preedit"
    );

    ime_events.borrow_mut().clear();
    win.set_ime_allowed(false);
    assert!(!win.window_state_lock().ime_allowed);
    assert_eq!(win.window_state_lock().ime_state, ImeState::Disabled);
    assert_eq!(ime_events.borrow().as_slice(), [Ime::Preedit(String::new(), None), Ime::Disabled]);

    // SAFETY: dispatches split UTF-16 surrogate pair for U+1F600 (`😀`) followed by ASCII `'z'`.
    unsafe {
        ignore(SendMessageW(hwnd, WM_CHAR, 0xD83D, 1));
        ignore(SendMessageW(hwnd, WM_CHAR, 0xDE00, 1));
        ignore(SendMessageW(hwnd, WM_CHAR, 'z' as usize, 1));
    }
    assert_eq!(
        key_events.borrow().as_slice(),
        [
            (
                ElementState::Pressed,
                Key::Character(SmolStr::new("😀")),
                Some("😀".to_owned()),
            ),
            (
                ElementState::Pressed,
                Key::Character(SmolStr::new("z")),
                Some("z".to_owned()),
            ),
        ]
    );
    assert!(all_unlocked.get(), "WindowState lock must not be held during Ime event emission");
    assert!(lp.active.runner_shared.take_panic_error().is_ok());
}
