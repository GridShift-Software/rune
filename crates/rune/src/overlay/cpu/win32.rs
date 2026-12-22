//! Windows live overlay integration on `CpuPainter` + `UpdateLayeredWindowIndirect` (`ULW_ALPHA`),
//! creating zero `wgpu`/GPU objects.

use crate::RendererKind;
use crate::overlay::{
    Availability, OverlayApp, OverlayCore, fade_alpha, frame, keys, placement, presence,
};
use crate::platform::win32::layered::{self, RealLayeredSeam};
use crate::window::DriverBridge;

use super::{
    CpuPaintEngine, CpuPaintOutcome, OverlayBackendChoice, OverlayTarget,
    format_surface_description, select_overlay_backend,
};

fn cpu_overlay_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4)
}

/// Live state of a Windows transparent overlay running permanently on `CpuPainter` +
/// `UpdateLayeredWindowIndirect` (`ULW_ALPHA`).
pub(in crate::overlay) struct CpuOverlay {
    pub(in crate::overlay) a11y: Option<crate::a11y::Adapter>,
    pub(in crate::overlay) poll_pace: crate::window::poll_pace::PollPace,
    pub(in crate::overlay) pace_grid: Option<crate::window::poll_pace::VSyncGrid>,
    pub(in crate::overlay) first_wake: crate::window::poll_pace::FirstWake,
    /// When a frame last changed what is on the screen.
    pub(in crate::overlay) shown_at: Option<crate::time::Instant>,
    /// The tick that a frame which was asked for waits for.
    pub(in crate::overlay) frame_waits: Option<crate::time::Instant>,
    /// A rest was asked for and waits for a frame that waits for its tick.
    pub(in crate::overlay) rest_waits: bool,
    /// The most instances a frame had since the overlay last started over.
    pub(in crate::overlay) most_drawn: usize,
    /// The monitor's refresh rate and when it was read (`EnumDisplaySettings`, a kernel call that
    /// costs more than the rest of pacing): read again every `REFRESH_TTL`, or once the window
    /// moves, changes scale or hides.
    pub(in crate::overlay) monitor_rate: Option<(crate::time::Instant, Option<u32>)>,
    pub(in crate::overlay) engine: CpuPaintEngine<RealLayeredSeam>,
    pub(in crate::overlay) window: std::sync::Arc<winit::window::Window>,
    pub(in crate::overlay) scale: f32,
    pub(in crate::overlay) size: (u32, u32),
}

impl CpuOverlay {
    /// The display's refreshes, as a poll's motion or the engine's own last saw them.
    fn grid(&self) -> Option<crate::window::poll_pace::VSyncGrid> {
        self.poll_pace.previous_grid().or(self.pace_grid)
    }

    fn note_painted(&mut self) { self.most_drawn = self.most_drawn.max(self.engine.painted()); }

    /// Whether the refresh that ends at the tick `next` has its frame.
    fn refresh_is_taken(&self, next: crate::time::Instant) -> bool {
        crate::window::poll_pace::refresh_is_taken(next, self.grid(), self.shown_at)
    }
}

impl OverlayCore {
    /// Whether this overlay should run on the Windows CPU layered path right now.
    pub(in crate::overlay) fn uses_cpu_layered(&mut self, app: &dyn OverlayApp) -> bool {
        let requested = if cfg!(feature = "cpu-boot") {
            self.requested_renderer
        } else {
            crate::RendererKind::Gpu
        };
        let choice = select_overlay_backend(
            OverlayTarget::current(),
            requested,
            app.has_compositor(),
            self.cpu_layered_failed,
        );
        if choice == OverlayBackendChoice::GpuCompositorOverride && !self.options.cpu_only && !self.compositor_override_logged {
            self.compositor_override_logged = true;
            let msg = format!(
                "overlay {} requested RendererKind::Cpu together with a Compositor; \
                 ignoring RendererKind::Cpu and running on GPU",
                self.name
            );
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                Some(self.name),
                &msg,
            );
        }
        choice.is_cpu_layered()
    }

    /// A `cpu_only` overlay never gets a GPU backend. When selection did not pick the CPU layered
    /// path, it reports the overlay unavailable with the reason instead and returns `true`; the
    /// caller then makes no window, surface or device.
    pub(in crate::overlay) fn refuses_gpu(&mut self, app: &mut dyn OverlayApp) -> bool {
        if !self.options.cpu_only {
            return false;
        }
        let reason = if !cfg!(feature = "cpu-boot") {
            "it is CPU only, and this build has no CPU overlay path (the cpu-boot feature is off)"
        } else if self.requested_renderer != RendererKind::Cpu {
            "it is CPU only but asks for RendererKind::Gpu"
        } else if app.has_compositor() {
            "it is CPU only but has a Compositor, which draws on the GPU"
        } else {
            "it is CPU only and its CPU layered setup failed"
        };
        self.fail(app, reason.into());
        true
    }

    pub(in crate::overlay) fn has_cpu(&self) -> bool {
        self.cpu.is_some()
    }

    fn cpu_window_origin(&self, window: &winit::window::Window) -> (i32, i32) {
        window
            .outer_position()
            .ok()
            .or(self.origin)
            .map_or((0, 0), |p| (p.x, p.y))
    }

    /// Creates the Windows layered overlay window and CPU painter without touching `gpu_pool`.
    /// Returns `true` if CPU setup succeeded, or `false` if it failed or fell back to GPU.
    pub(in crate::overlay) fn prepare_cpu(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &winit::event_loop::ActiveEventLoop,
        showing: bool,
    ) -> bool {
        use winit::platform::windows::WindowAttributesExtWindows;

        if self.cpu.is_some() || (!showing && self.defers_gpu()) { return true; }
        self.fit_for_show_in(app, Some(event_loop));
        self.resolve_size(event_loop);
        let flags = layered::window_attrs_for_cpu_layered();
        // The window is born with the styles `OverlayWindow::new_layered_cpu` asks for, so it never
        // was an app window: no taskbar button to have the shell remove, no caption to theme.
        let mut attrs = self
            .base_window_attributes(flags.transparent)
            .with_visible(false)
            .with_created_styles(winit::platform::windows::CreatedStyles {
                tool_window: true,
                no_activate: !self.options.keys.takes_keys(),
                layered: true,
                click_through: self.options.input.resolved(self.interactive) != crate::OverlayInput::All,
            })
            .with_undecorated_shadow(false)
            .with_no_redirection_bitmap(flags.no_redirection_bitmap);
        if let Some(p) = placement::position(event_loop, self.at, &self.options, self.pointer_edge) {
            attrs = attrs.with_position(p);
        }
        let window = match crate::platform::win32::dark_mode::with_system_theme_query(|| event_loop.create_window(attrs)) {
            Ok(window) => std::sync::Arc::new(window),
            Err(error) => {
                self.fail(app, format!("could not create its window: {error}"));
                return false;
            }
        };
        super::subscribe_cpu_window(
            &window,
            crate::window::displays::track,
            crate::platform::text_scale::track,
        );
        crate::platform::accent::track(&window);
        crate::platform::scroll_bars::track(&window);
        crate::platform::preferences::follow_windows_dark(&window);
        self.dark = crate::window::resolve_window_dark(
            None,
            crate::platform::preferences::reread_dark(),
            window.theme(),
        );
        app.rt_mut().set_system_dark(self.dark);
        if self.cursor.is_none() {
            self.cursor = Some(crate::cursor::os::OsCursor::new());
        }
        window
            .set_cursor_hittest(self.options.input.resolved(self.interactive) == crate::OverlayInput::All)
            .ok();
        let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
        let native = match crate::platform::win32::OverlayWindow::new_layered_cpu(
            &window,
            self.interactive,
            &self.options,
            wake.clone(),
        ) {
            Ok(native) => native,
            Err(error) => {
                drop(window);
                self.fallback_from_cpu_layered(app, event_loop, showing, error);
                return false;
            }
        };
        if self.options.keys.takes_keys() {
            let paste_wake = wake.clone();
            crate::platform::win32::wm_paste::install(&window, move || {
                if let Some(w) = &paste_wake {
                    w();
                }
            });
        }
        // A new surface must build its first view without the previous adapter's tree.
        app.rt_mut().a11y_deactivate();
        let a11y = if crate::a11y::env_a11y_disabled() {
            None
        } else {
            wake.and_then(|w| crate::a11y::Adapter::new(&window, w))
        };
        let scale = crate::window::backing_scale(&window);
        let size = layered::bounded_layered_size(self.at.size, scale);
        let mut engine = CpuPaintEngine::new(RealLayeredSeam, self.cpu_paint_threads.unwrap_or_else(cpu_overlay_threads));
        if let Err(error) = engine.presenter.ensure_surface(size) {
            drop(native);
            drop(a11y);
            drop(window);
            self.fallback_from_cpu_layered(app, event_loop, showing, error);
            return false;
        }
        crate::sync::lock_unpoisoned(&self.shared.native).1 = crate::OverlayCapabilities::placed(
            native.capture_exclusion(),
            keys::keys_support(self.options.keys, true),
            crate::OverlaySupport::Supported,
        );
        self.shared.native_window.store(native.raw_hwnd(), std::sync::atomic::Ordering::Release);
        self.native = Some(native);
        {
            let rt = app.rt_mut();
            crate::render::cpu_boot::attach_text(&mut rt.text.atlas);
            rt.transparent = true;
            rt.set_viewport(self.at.size, scale);
            crate::overlay::surface::apply_attached_cpu_renderer(rt);
            #[cfg(feature = "windows-system-material")]
            rt.paint.set_windows_acrylic_materials(false);
        }
        *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(None));
        self.place_window(app.rt_mut(), event_loop, &window);
        self.cpu = Some(CpuOverlay {
            a11y,
            poll_pace: crate::window::poll_pace::PollPace::default(),
            first_wake: crate::window::poll_pace::FirstWake::default(),
            shown_at: None,
            frame_waits: None,
            rest_waits: false,
            most_drawn: 0,
            pace_grid: None,
            monitor_rate: None,
            engine,
            window,
            scale,
            size,
        });
        self.sync_window_backdrop(app.rt_mut(), false);
        crate::sync::lock_unpoisoned(&self.shared.failure).take();
        self.set_availability_notify(app, Availability::Available);
        if !self.animate_reveal {
            app.rt_mut().settle_reveal();
        }
        self.dirty = true;
        self.idle = true;
        if self.options.prewarm && !(showing && self.defers_gpu()) {
            app.frame(0.0);
            app.rt_mut().settle_reveal();
            app.frame(0.0);
            self.clock.hold(crate::time::now());
            self.publish_regions(app.rt());
        }
        if !self.surface.announced() && let Some(created) = &mut self.on_created {
            self.surface.announce();
            let (window_number, capabilities) = *crate::sync::lock_unpoisoned(&self.shared.native);
            created(crate::OverlayCreated { window_number, capabilities });
        }
        true
    }

    /// One-shot fallback from a failed Windows CPU layered setup or first present to the normal GPU
    /// overlay path, or to `Unavailable` for a CPU-only overlay. The failed window is released with
    /// all its owners, so `native_window` turns `None` and the next window made is announced
    /// through `on_created` again.
    fn fallback_from_cpu_layered(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &winit::event_loop::ActiveEventLoop,
        showing: bool,
        error: String,
    ) {
        if self.options.cpu_only {
            self.release();
            self.fail(app, format!("its CPU layered setup failed ({error}) and it is CPU only"));
            return;
        }
        let msg = format!(
            "overlay {} CPU layered setup failed ({error}); falling back to GPU",
            self.name
        );
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Overlay,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
            Some(self.name),
            &msg,
        );
        self.cpu_layered_failed = true;
        self.release();
        {
            let rt = app.rt_mut();
            rt.set_renderer_kind(RendererKind::Gpu);
            rt.images.set_exact_pages(false);
            crate::overlay::surface::clear_detached_render_tier(rt);
        }
        self.prepare(app, event_loop, showing);
    }

    /// Shows a Windows CPU layered overlay, painting frame 1 into the DIB before revealing so
    /// initial `UpdateLayeredWindowIndirect` errors fall back cleanly before showing a blank window.
    /// Returns `true` if handled on CPU, or `false` if it fell back to the GPU path.
    pub(in crate::overlay) fn show_cpu(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &winit::event_loop::ActiveEventLoop,
        fade: std::time::Duration,
    ) -> bool {
        let fading = self.presence.fading();
        let prev_size = self.at.size;
        self.resolve_size(event_loop);
        if self.cpu.is_none() && !self.prepare_cpu(app, event_loop, true) {
            return !self.cpu_layered_failed;
        }
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return true };
        self.resume_live(app);
        if prev_size != self.at.size { self.resized(app, event_loop); }
        if !fading { self.settle_before_reveal(app.rt_mut()); }
        if self.position_owner.is_managed() { self.place_window(app.rt_mut(), event_loop, &window); }
        else { self.sync_origin(app.rt_mut(), &window); }
        self.rescale_cpu(app, crate::window::backing_scale(&window));
        if let Some(cpu) = self.cpu.as_mut() { cpu.engine.invalidate_full(); }
        // This frame already shows every request taken with the show: it claims their callbacks.
        app.take_after_presented();
        let now = crate::time::now();
        let (animating, _dt) = frame::step(app, &mut self.clock, now, false);
        if let Some(next) = self.take_live_fit_resize(app.rt_mut()) {
            self.apply_content_resize_cpu(app, Some(event_loop), next);
        }
        self.sync_cpu_after_step(app);
        crate::system_material::announce(&mut self.on_materials, app.rt());
        let origin = self.origin.map_or_else(|| self.cpu_window_origin(&window), |p| (p.x, p.y));
        let Some(hwnd) = crate::platform::win32::hwnd(&window) else {
            self.fallback_from_cpu_layered(app, event_loop, true, "overlay window has no HWND".into());
            return !self.cpu_layered_failed;
        };
        let (outcome, again) = {
            let Some(cpu) = self.cpu.as_mut() else { return true };
            let size = cpu.size;
            let again = cpu.engine.record(app, size);
            let outcome = cpu.engine.paint_and_present(self.name, hwnd as isize, origin, size, 255, app.rt_mut());
            cpu.note_painted();
            (outcome, again)
        };
        match outcome {
            CpuPaintOutcome::Presented { degraded, .. } | CpuPaintOutcome::Unchanged { degraded } => {
                *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(degraded));
            }
            CpuPaintOutcome::HeldPreviousFrame { .. } => {}
            CpuPaintOutcome::FrameOneUnavailable { message, .. } => {
                self.fail(app, message);
                return true;
            }
            CpuPaintOutcome::SeamFailed { error, .. } => {
                self.fallback_from_cpu_layered(app, event_loop, true, error);
                return !self.cpu_layered_failed;
            }
        }
        self.show_window(app, &window, fade);
        self.sync_window_backdrop(app.rt_mut(), true);
        frame::record_presented(false);
        let after_ids = app.rt_mut().take_after_presented();
        self.note_overlay_committed(app, false, true);
        let effects = self.presence.step(presence::Event::Show, self.release);
        self.carry_out(app, effects);
        self.after_hidden_shown(app);
        self.publish_screen_transform(app.rt());
        self.hidden_pace.reset();
        self.backoff_step(crate::window::BackoffEvent::Revealed);
        let submitted = crate::time::now();
        self.meter.presented();
        self.note_presented(submitted);
        if let Some(cpu) = self.cpu.as_mut() { cpu.shown_at = Some(submitted); }
        self.dirty = false;
        self.runtime_idle = frame::idle_after(app.rt(), animating, None);
        self.idle = self.runtime_idle && !again;
        self.pace_cpu_after_present(submitted);
        self.deliver_layered_presented(app, after_ids);
        true
    }

    /// Steps a fading-out Windows CPU overlay's `SourceConstantAlpha` without repainting `CpuPainter`.
    pub(in crate::overlay) fn fade_cpu(&mut self, alpha: u8) {
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return };
        let Some(hwnd) = crate::platform::win32::hwnd(&window) else { return };
        let origin = self.cpu_window_origin(&window);
        if let Some(cpu) = self.cpu.as_mut()
            && let Err(error) = cpu.engine.present_fade(hwnd as isize, origin, alpha)
        {
            let msg = format!("overlay {} CPU layered fade failed: {error}", self.name);
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::OverlayPresentFailed,
                Some(self.name),
                &msg,
            );
        }
    }

    /// Frees the retained DIB buffer when a CPU overlay finishes hiding.
    pub(in crate::overlay) fn on_hide_cpu(&mut self) {
        if let Some(cpu) = self.cpu.as_mut() {
            cpu.engine.on_hide();
            let _ = cpu.poll_pace.step(crate::window::poll_pace::PollPaceEvent::Reset);
            cpu.pace_grid = None;
            cpu.monitor_rate = None;
        }
    }

    /// Rescales a live CPU overlay after a size or monitor DPI change.
    pub(in crate::overlay) fn rescale_cpu(&mut self, app: &mut dyn OverlayApp, scale: f32) {
        let Some(cpu) = self.cpu.as_mut() else { return };
        let next_size = layered::bounded_layered_size(self.at.size, scale);
        if (cpu.scale - scale).abs() < f32::EPSILON && cpu.size == next_size { return; }
        (cpu.scale, cpu.size) = (scale, next_size);
        cpu.engine.invalidate_full();
        app.rt_mut().set_viewport(self.at.size, scale);
        self.publish_screen_transform(app.rt());
        self.dirty = true;
        self.release_frame_hold();
    }

    /// Resizes a live CPU overlay window and refreshes placement/origin/scale.
    pub(in crate::overlay) fn resized_cpu(&mut self, app: &mut dyn OverlayApp, event_loop: &winit::event_loop::ActiveEventLoop) {
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return };
        let _size = window.request_inner_size(winit::dpi::LogicalSize::new(self.at.size.0 as f64, self.at.size.1 as f64));
        if self.position_owner.is_managed() { self.place_window(app.rt_mut(), event_loop, &window); }
        else { self.sync_origin(app.rt_mut(), &window); }
        self.rescale_cpu(app, crate::window::backing_scale(&window));
    }

    /// Releases the CPU overlay's DIB, a11y adapter, Win32 subclass, and window in safe order.
    pub(in crate::overlay) fn release_cpu(&mut self) {
        let cpu = self.cpu.take();
        self.clear_screen_transform();
        if let Some(CpuOverlay { a11y, engine, window, .. }) = cpu {
            drop(a11y);
            drop(engine);
            self.native.take();
            self.shared.native_window.store(0, std::sync::atomic::Ordering::Release);
            self.backdrop_tracker = Default::default();
            drop(window);
            *crate::sync::lock_unpoisoned(&self.shared.surface) = None;
        }
    }

    fn sync_cpu_after_step(&mut self, app: &mut dyn OverlayApp) {
        if let Some(backdrop) = app.rt_mut().host.window_backdrop_request.take() {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(app.rt_mut(), false);
        }
        self.take_window_requests(app.rt_mut());
        self.clipboard.flush_core(app.rt_mut());
        if self.options.keys.takes_keys() && let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) {
            let focused = window.has_focus();
            crate::input::host_events::sync_ime(&window, app.rt_mut(), &mut self.ime, focused);
        }
        self.publish_regions(app.rt());
    }

    fn pace_cpu_after_present(&mut self, submitted: crate::time::Instant) {
        if self.idle {
            self.backoff.step(crate::window::BackoffEvent::Lapsed);
            self.meter.set_pacing(crate::Pacing::Idle);
            return;
        }
        let next_tick = if let Some(cpu) = self.cpu.as_mut() {
            let mhz = match cpu.monitor_rate {
                Some((at, mhz))
                    if submitted.saturating_duration_since(at) < crate::window::poll_pace::REFRESH_TTL => mhz,
                _ => {
                    let mhz = cpu
                        .window
                        .current_monitor()
                        .and_then(|m| m.refresh_rate_millihertz());
                    cpu.monitor_rate = Some((submitted, mhz));
                    mhz
                }
            };
            let grid = crate::platform::win32::vsync_grid(submitted, mhz, cpu.pace_grid);
            cpu.pace_grid = grid;
            grid.map_or(submitted + crate::window::TIMER_FRAME, |g| {
                crate::window::poll_pace::next_tick(submitted, g)
            })
        } else {
            submitted + crate::window::TIMER_FRAME
        };
        self.backoff.step(crate::window::BackoffEvent::At(next_tick));
        self.meter.set_pacing(crate::Pacing::Unpaced);
    }

    /// The tick the next frame of a motion comes at, the engine's own or a poll's.
    fn next_tick(&self) -> Option<crate::time::Instant> {
        self.backoff.deadline().into_iter().chain(self.cpu.as_ref().and_then(|cpu| cpu.poll_pace.tick())).min()
    }

    /// That tick, if a frame asked for now waits for it: a refresh gets one frame while something
    /// moves.
    fn taken_until(&self) -> Option<crate::time::Instant> {
        self.next_tick().filter(|next| self.cpu.as_ref().is_some_and(|cpu| cpu.refresh_is_taken(*next)))
    }

    /// Draws one frame on the Windows CPU layered path and paces animating frames via
    /// `PollPace` + `vsync_grid` (stopping all wakes when idle). Always returns `false` so the
    /// event loop sleeps until the next vblank tick instead of spinning `ControlFlow::Poll`.
    pub(in crate::overlay) fn draw_cpu(&mut self, app: &mut dyn OverlayApp, event_loop: Option<&winit::event_loop::ActiveEventLoop>) -> bool {
        let now = crate::time::now();
        self.presence_due(app, now);
        if !self.presence.drawing() {
            crate::haptics::flush_live(app.rt_mut(), false);
            return false;
        }
        self.apply_input(app.rt());
        if self.cpu.is_none() { return false; }
        self.tick_frame_hold(now);
        let dirty = self.dirty
            || app.rt().has_input_waiting()
            || app.rt().has_pending_after_presented()
            || self.after_committed.has_waiting_commit();
        let gate = frame::Gate {
            prewarm: false, occluded: false, awaiting_frame: false,
            dirty, idle: self.idle,
            retry: if dirty { self.taken_until() } else { self.next_tick() },
            missed_this_turn: self.turn_frame.missed(),
            held: self.frame_hold.is_holding(),
        };
        let turn = frame::turn(gate, crate::time::now);
        if let Some(cpu) = self.cpu.as_mut() { cpu.frame_waits = frame::waits_until(gate, turn); }
        if turn != frame::Turn::Draw {
            self.open_popup(app);
            self.open_file_dialog(app);
            return false;
        }
        self.backoff_step(crate::window::BackoffEvent::Lapsed);
        self.meter.redraw(true);
        let frame_now = crate::time::now();
        // A frame only the app's own picture asks for (`OverlaySpec::scene_paint`) can leave a runtime
        // at rest as it is, while what that built last still stands. Few do: `wake_due` marks the
        // overlay dirty for the tick a motion's next frame comes at, and `redraw` for its own.
        let runtime_idle = self.runtime_idle && app.rt().build_stands();
        let animating = frame::step_runtime_core(app, &mut self.clock, frame_now, false, runtime_idle, self.dirty, false).animating;
        let _ = app.rt_mut().take_hold_frame();
        self.reset_frame_hold();
        if let Some(next) = self.take_live_fit_resize(app.rt_mut()) {
            self.apply_content_resize_cpu(app, event_loop, next);
        }
        self.sync_cpu_after_step(app);
        crate::system_material::announce(&mut self.on_materials, app.rt());
        let alpha = match self.presence {
            presence::Presence::FadingOut { until, length, .. } => {
                fade_alpha(until, length, frame_now)
            }
            _ => 255,
        };
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return false };
        let origin = self.origin.map_or_else(|| self.cpu_window_origin(&window), |p| (p.x, p.y));
        let Some(hwnd) = crate::platform::win32::hwnd(&window) else {
            self.fail_waiting_after_committed(app);
            return false;
        };
        let prev_degraded = self.cpu.as_ref().and_then(|c| c.engine.active_degraded());
        let (outcome, again) = {
            let Some(cpu) = self.cpu.as_mut() else { return false };
            let size = cpu.size;
            let again = cpu.engine.record(app, size);
            let outcome = cpu.engine.paint_and_present(self.name, hwnd as isize, origin, size, alpha, app.rt_mut());
            cpu.note_painted();
            (outcome, again)
        };
        let mut presented = false;
        let mut committed = false;
        match outcome {
            CpuPaintOutcome::Presented { degraded, .. } => {
                presented = true;
                committed = true;
                if degraded != prev_degraded {
                    *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(degraded));
                }
                frame::record_presented(false);
            }
            CpuPaintOutcome::Unchanged { degraded } => {
                committed = true;
                if degraded != prev_degraded {
                    *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(degraded));
                }
            }
            CpuPaintOutcome::HeldPreviousFrame { .. } => {}
            CpuPaintOutcome::FrameOneUnavailable { message, .. } => {
                self.fail(app, message);
            }
            CpuPaintOutcome::SeamFailed { error, .. } => {
                let msg = format!("overlay {} CPU layered present failed: {error}", self.name);
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::OverlayPresentFailed,
                    Some(self.name),
                    &msg,
                );
            }
        }
        if let Some(cpu) = self.cpu.as_mut() {
            let next = cpu.grid().map_or(now + crate::window::TIMER_FRAME, |g| crate::window::poll_pace::next_tick(now, g));
            let taken = presented || cpu.refresh_is_taken(next);
            cpu.first_wake.step(crate::window::poll_pace::FirstWakeEvent::Ran { taken });
        }
        self.note_overlay_committed(app, false, committed);
        let submitted = crate::time::now();
        crate::haptics::flush_live(app.rt_mut(), true);
        let mut after_ids = Vec::new();
        if presented {
            after_ids = app.rt_mut().take_after_presented();
            self.meter.presented();
            self.note_presented(submitted);
            if let Some(cpu) = self.cpu.as_mut() { cpu.shown_at = Some(submitted); }
            if app.rt().has_pending_subtree_captures() {
                let rt = app.rt_mut();
                let requests = rt.take_subtree_captures();
                if let Some(cpu) = self.cpu.as_mut() {
                    for (id, key) in requests {
                        let res = cpu.engine.painter.capture_subtree_core(rt, &key);
                        rt.resolve_subtree_capture(id, res);
                    }
                } else {
                    for (id, key) in requests {
                        let res = rt.capture_subtree_pixels_core(&key);
                        rt.resolve_subtree_capture(id, res);
                    }
                }
                self.dirty = true;
            }
        } else if self.rest == crate::window::Rest::Idle {
            // No rest follows a frame at rest that shows nothing new.
            app.rt_mut().text.atlas.fold();
        }
        self.dirty = false;
        self.runtime_idle = frame::idle_after(app.rt(), animating, None);
        self.idle = self.runtime_idle && !again;
        self.pace_cpu_after_present(submitted);
        self.deliver_layered_presented(app, after_ids);
        self.open_popup(app);
        self.open_file_dialog(app);
        false
    }
}
