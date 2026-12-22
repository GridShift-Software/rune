//! The stand-in for the window host of an app that starts without a window.
//!
//! `App::windowless` left a launch with a host that draws nothing: a runtime with its tree, scene,
//! text and input tables, for a window that may never open. Until something is asked of the app
//! itself its slot now holds a [`Dormant`], which keeps the app's queues connected and hands the
//! loop its overlays. The first request (`AppHandle::open`, `update`, `quit`, a reopen) builds the
//! host from the same app as the launch would have, and the loop puts it in the slot before the
//! request reaches it (`AnyHost::awaken`).

use super::*;
use crate::app::{App, SharedCore};
use crate::open_url::incoming::Listeners;
use crate::overlay::{OverlayDefaults, PendingOverlay};
use crate::platform::reopen::Candidate;

/// Attached at launch, since either can be called from any thread before the host exists.
pub(super) type Guards = (crate::shortcuts::Guard, crate::native_menu::MenuGuard);

type Build = Box<dyn FnOnce() -> Box<dyn AnyHost>>;

pub(super) struct Dormant {
    key: String,
    shared: Arc<SharedCore>,
    overlay_defaults: OverlayDefaults,
    app_woken: WakeGate,
    reopenable: bool,
    /// Makes the host. Gone once it did, or once the app has ended.
    build: Option<Build>,
}

/// Whether a stand-in can hold the place of `app`'s host. No tool argument may need the host.
pub(super) fn fits<S: 'static>(app: &App<S>, args: &Args, cx: &Start<'_>) -> bool {
    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
    let inspected = cx.inspect_socket;
    #[cfg(not(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test)))]
    let inspected = false;
    let _ = cx;
    let plain = args.scene.is_none()
        && args.playground.is_none()
        && args.window_script.is_none()
        && args.trace.is_none()
        && args.frames.is_none()
        && args.font_smoothing.is_none()
        && args.inspect_socket.is_none();
    cfg!(target_os = "windows") && plain && !inspected && app.window_can_wait() && !app.shared.core.asked()
}

impl Dormant {
    /// Takes over what a launch does for `spec`'s app without its host. `init` has run.
    pub(super) fn new<S: 'static>(mut spec: WindowSpec<S>, args: Args, cx: Start<'_>, incoming: Listeners) -> Self {
        // Overlays play video through the same hook, which only a window host enables.
        #[cfg(feature = "media")]
        crate::runtime::hooks::enable_video_playback();
        let Start { proxy, slot, gpu, wayland, traced, overlays, on_display_close, on_displays, .. } = cx;
        let app = &mut spec.app;
        overlays.append(&mut app.overlays);
        on_display_close.extend(app.on_display_close.take());
        on_displays.extend(app.on_displays.take());
        if let Some(after) = spec.options.apply_pending_extra(
            &mut app.macos_window,
            &mut app.windows_window,
            &mut app.linux_window,
            &mut app.resize_edges,
            &mut app.transient,
        ) {
            app.rest_after = after;
        }
        let app_woken = WakeGate::new();
        let loop_proxy = proxy.clone();
        app.shared.core.connect(app_woken.waker(move || loop_proxy.send_event(WakeEvent::App(slot)).is_ok()));
        // A shortcut or menu call is something asked of the app.
        let core = app.shared.core.clone();
        let guards = (
            crate::shortcuts::Guard::attach(&app.shared, Arc::new(move || core.wake()), false, wayland),
            crate::native_menu::hooks::attach(&app.shared, false),
        );
        Self {
            key: spec.key.clone(),
            shared: app.shared.core.clone(),
            overlay_defaults: OverlayDefaults::of_app(app),
            app_woken,
            reopenable: !app.macos_window.nonactivating_panel && !app.windows_window.no_activate,
            build: Some(Box::new(move || {
                // The launch took the overlays and the hooks already.
                let (mut overlays, mut on_display_close, mut on_displays) = (Vec::new(), Vec::new(), Vec::new());
                let cx = Start {
                    proxy,
                    slot,
                    gpu,
                    wayland,
                    traced,
                    dynamic: false,
                    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
                    inspect_socket: false,
                    overlays: &mut overlays,
                    on_display_close: &mut on_display_close,
                    on_displays: &mut on_displays,
                    #[cfg(all(debug_assertions, not(target_os = "android")))]
                    dev_states: &mut std::collections::HashMap::new(),
                    guards: Some(guards),
                };
                Box::new(Host::new(spec, None, args, cx, true, incoming))
            })),
        }
    }

    /// The host, if it is `needed` or something was asked of the app since the last look.
    fn leave(&mut self, needed: bool) -> Option<Box<dyn AnyHost>> {
        // Cleared before the look, so a request that comes after it wakes the loop again.
        self.app_woken.clear();
        if !needed && !self.shared.asked() {
            return None;
        }
        self.build.take().map(|build| build())
    }
}

impl AnyHost for Dormant {
    fn awaken(&mut self, event_loop: &ActiveEventLoop, needed: bool) -> Option<Box<dyn AnyHost>> {
        let mut host = self.leave(needed)?;
        host.resumed(event_loop);
        Some(host)
    }
    fn resumed(&mut self, _event_loop: &ActiveEventLoop) {}
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: WakeEvent) {}
    fn owns(&self, _id: WindowId) -> bool { false }
    fn window_event(&mut self, _event_loop: &ActiveEventLoop, _id: WindowId, _event: WindowEvent) {}
    fn key(&self) -> Option<&str> { Some(&self.key) }
    fn finished(&self) -> bool { self.build.is_none() }
    fn has_pending_overlays(&self) -> bool { crate::runtime::hooks::has_pending_overlays(&self.shared) }
    fn take_pending_overlays(&mut self) -> Vec<Box<dyn PendingOverlay>> {
        crate::runtime::hooks::take_pending_overlays(&self.shared, &self.overlay_defaults)
    }
    fn reopen_candidate(&self) -> Candidate {
        Candidate { reopenable: self.reopenable && !self.finished(), main: true, ..Default::default() }
    }
    fn terminate(&mut self) {
        if self.build.take().is_some() {
            self.shared.close_host();
        }
    }
}

#[cfg(test)]
#[path = "dormant_tests.rs"]
mod tests;
