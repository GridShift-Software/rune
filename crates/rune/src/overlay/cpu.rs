//! Opt-in permanent CPU presentation path for transparent overlays on Windows
//! (`OverlaySpec::renderer(RendererKind::Cpu)`).
//!
//! Keeps the default `RendererKind::Gpu` overlay path untouched (`overlay/draw.rs` and
//! `overlay/surface.rs` take zero new branches for GPU overlays). On Windows, a CPU overlay creates
//! zero `wgpu::Instance`/`Adapter`/`Device`/`Surface`/`Renderer` objects, paints premultiplied
//! transparent BGRA frames (`clear = [0.0; 4]`, `Scene::lcd(false)`) through `CpuPainter`, and
//! presents them through documented Win32 `UpdateLayeredWindowIndirect` (`ULW_ALPHA`) via
//! `platform::win32::layered::LayeredPresenter`.

#[cfg(any(target_os = "windows", test))]
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Painted, Scene, Target};
#[cfg(any(target_os = "windows", test))]
use crate::runtime::{RuntimeCore, SceneFrame};
use crate::RendererKind;

#[cfg(target_os = "windows")]
use crate::platform::win32::layered::{LayeredPresenter, LayeredSeam};
#[cfg(all(test, not(target_os = "windows")))]
use crate::platform::win32_layered::{LayeredPresenter, LayeredSeam};

#[cfg(target_os = "windows")]
#[path = "cpu/win32.rs"]
mod win32;
#[cfg(target_os = "windows")]
pub(in crate::overlay) use win32::CpuOverlay;

/// Subscribes a newly created CPU layered overlay window to display tracking and live OS
/// accessibility text-scale updates (`UISettings.TextScaleFactorChanged` on Windows), matching
/// `OverlayCore::window` on the GPU path.
#[cfg(any(target_os = "windows", test))]
#[inline]
pub(in crate::overlay) fn subscribe_cpu_window<W>(
    window: &W,
    track_displays: impl FnOnce(&W),
    follow_text_scale: impl FnOnce(&W),
) {
    track_displays(window);
    follow_text_scale(window);
}

/// Target OS classification for the pure overlay backend selection policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayTarget {
    Windows,
    MacOs,
    Linux,
    Other,
}

impl OverlayTarget {
    #[inline]
    pub(crate) const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// Pure backend selection decision for an overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayBackendChoice {
    /// Default GPU presentation through `wgpu`.
    Gpu,
    /// Opt-in Windows permanent CPU layered presentation (`UpdateLayeredWindowIndirect`).
    WindowsCpuLayered,
    /// `RendererKind::Cpu` was requested alongside `.compositor(...)`; stay on GPU and log once.
    GpuCompositorOverride,
    /// `RendererKind::Cpu` was requested, but Win32 layered setup failed once; stay on GPU.
    GpuAfterLayeredFailure,
    /// `RendererKind::Cpu` was requested on a platform that ignores it in Step 1 (stay on GPU).
    GpuPlatformUnsupported,
}

impl OverlayBackendChoice {
    #[inline]
    pub(crate) const fn is_cpu_layered(self) -> bool {
        matches!(self, Self::WindowsCpuLayered)
    }

    #[inline]
    pub(crate) const fn renderer_kind(self) -> RendererKind {
        if self.is_cpu_layered() {
            RendererKind::Cpu
        } else {
            RendererKind::Gpu
        }
    }
}

/// Pure selection policy deciding whether an overlay enters the Windows CPU layered path.
///
/// An overlay enters `WindowsCpuLayered` if and only if:
/// `target == Windows && requested == RendererKind::Cpu && !has_compositor && !cpu_layered_failed`.
#[inline]
pub(crate) const fn select_overlay_backend(
    target: OverlayTarget,
    requested: RendererKind,
    has_compositor: bool,
    cpu_layered_failed: bool,
) -> OverlayBackendChoice {
    match requested {
        RendererKind::Cpu => {
            if !matches!(target, OverlayTarget::Windows) {
                OverlayBackendChoice::GpuPlatformUnsupported
            } else if has_compositor {
                OverlayBackendChoice::GpuCompositorOverride
            } else if cpu_layered_failed {
                OverlayBackendChoice::GpuAfterLayeredFailure
            } else {
                OverlayBackendChoice::WindowsCpuLayered
            }
        }
        RendererKind::Gpu => OverlayBackendChoice::Gpu,
        _ => OverlayBackendChoice::Gpu,
    }
}

/// Whether an overlay requesting `requested` presents through the Windows CPU layered path when
/// it first opens, before any layered setup has had a chance to fail. Launch uses this to skip the
/// GPU prewarm for overlays that never create a device.
pub(crate) fn opens_on_cpu_layered(requested: RendererKind, has_compositor: bool) -> bool {
    let requested = if cfg!(feature = "cpu-boot") { requested } else { RendererKind::Gpu };
    select_overlay_backend(OverlayTarget::current(), requested, has_compositor, false).is_cpu_layered()
}

/// How a permanent CPU overlay reacts when `CpuPainter` reports `NeedsGpu`.
///
/// Unlike opaque-window `CpuFirst`, a CPU overlay never silently hands over to the GPU (which
/// would discard its 42-129 MiB memory saving).
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NeedsGpuAction {
    /// Paint live via `Scene::degraded(true)`, log once, and note the reason in `surface_description`.
    DegradedPaint(NeedsGpu),
    /// Non-degradable reason after a frame was already presented: log once and hold previous pixels.
    HoldPreviousFrame(NeedsGpu),
    /// Non-degradable reason on frame 1 before anything presented: mark `Availability::Unavailable`.
    UnavailableFrameOne(NeedsGpu),
}

#[cfg(any(target_os = "windows", test))]
#[inline]
pub(crate) const fn classify_needs_gpu(reason: NeedsGpu, has_presented: bool) -> NeedsGpuAction {
    if reason.is_degradable() {
        NeedsGpuAction::DegradedPaint(reason)
    } else if has_presented {
        NeedsGpuAction::HoldPreviousFrame(reason)
    } else {
        NeedsGpuAction::UnavailableFrameOne(reason)
    }
}

/// What a CPU overlay does for a rest that was asked for (`Tx::request_cold_trim`).
#[cfg(any(target_os = "windows", test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AskedRest {
    /// The rest waits for a frame that waits for its tick: only that shows how much of the view is left.
    WaitsForFrame,
    /// Most of the view is gone, and tables and caches still have room for all of it: they go, and one
    /// frame makes what is left anew.
    StartsOver,
    /// It gives back what the frame on screen does not need.
    GivesBack,
}

/// The next step of a rest that was asked for. `most` is the most instances a frame had since the
/// overlay last started over, `painted` those of the last one.
#[cfg(any(target_os = "windows", test))]
pub(crate) const fn asked_rest(waits: bool, most: usize, painted: usize) -> AskedRest {
    if waits {
        AskedRest::WaitsForFrame
    } else if most > painted * 2 {
        AskedRest::StartsOver
    } else {
        AskedRest::GivesBack
    }
}

/// Formats `OverlayHandle::surface_description()` for a Windows CPU layered overlay.
#[cfg(any(target_os = "windows", test))]
pub(crate) fn format_surface_description(degraded: Option<NeedsGpu>) -> String {
    match degraded {
        None => "CpuPainter (Win32 layered, ULW_ALPHA)".to_owned(),
        Some(reason) => format!("CpuPainter (Win32 layered, degraded: {reason:?})"),
    }
}

/// Bit index for once-per-reason logging of `NeedsGpu` variants.
#[cfg(any(target_os = "windows", test))]
const fn needs_gpu_bit(reason: NeedsGpu) -> u16 {
    match reason {
        NeedsGpu::LinearBlend => 1 << 0,
        NeedsGpu::NativeSurface => 1 << 1,
        NeedsGpu::SlugText => 1 << 2,
        NeedsGpu::LayerBlur => 1 << 3,
        NeedsGpu::ElementShader => 1 << 10,
        NeedsGpu::LayerMask => 1 << 11,
        NeedsGpu::LayerMotionBlur => 1 << 12,
        NeedsGpu::ScrollFadeBlur => 1 << 13,
        NeedsGpu::LayerDropShadow => 1 << 14,
        NeedsGpu::TurnedLayer => 1 << 4,
        NeedsGpu::BackdropBlur => 1 << 5,
        NeedsGpu::Effect => 1 << 6,
        NeedsGpu::OutlineGlyph => 1 << 7,
        NeedsGpu::UnknownKind => 1 << 8,
        NeedsGpu::Target => 1 << 9,
    }
}

#[cfg(target_os = "windows")]
use crate::platform::win32::backdrop::BackdropInputs as WinBackdropInputs;
#[cfg(all(test, not(target_os = "windows")))]
use crate::platform::win32_backdrop::BackdropInputs as WinBackdropInputs;

/// Builds Windows DWM backdrop inputs for a CPU overlay (`cpu_painter: true`, `alpha_mode: None`,
/// `device_type: None`) so `surface_supports_dwm` is always `false` and zero DWM calls are issued.
#[cfg(any(target_os = "windows", test))]
pub(crate) const fn cpu_backdrop_inputs(requested: crate::WindowBackdrop, build: Option<u32>) -> WinBackdropInputs {
    WinBackdropInputs {
        requested, build, transparent: true,
        swapchain: rune_gpu::Dx12SwapchainKind::DxgiFromVisual,
        alpha_mode: None, cpu_painter: true, device_type: None,
    }
}

/// Result of painting and presenting one CPU overlay frame through [`CpuPaintEngine`].
#[cfg(any(target_os = "windows", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum CpuPaintOutcome {
    /// Painted and presented to the layered window (optionally degraded).
    Presented {
        degraded: Option<NeedsGpu>,
        newly_logged: Option<NeedsGpu>,
    },
    /// Steady frame with zero dirty pixels; skipped `UpdateLayeredWindowIndirect`.
    Unchanged {
        degraded: Option<NeedsGpu>,
    },
    /// Non-degradable `NeedsGpu` mid-session: held the previously presented pixels untouched.
    HeldPreviousFrame {
        reason: NeedsGpu,
        newly_logged: bool,
    },
    /// Non-degradable `NeedsGpu` on frame 1: overlay must report `Availability::Unavailable`.
    FrameOneUnavailable {
        reason: NeedsGpu,
        message: String,
    },
    /// Win32 DIB creation or `UpdateLayeredWindowIndirect` failed.
    SeamFailed {
        error: String,
        initial: bool,
    },
}

/// Paint + layered-present state machine generic over [`LayeredSeam`], tested directly off screen
/// on every platform and instantiated with `RealLayeredSeam` on Windows.
#[cfg(any(target_os = "windows", test))]
pub(crate) struct CpuPaintEngine<S: LayeredSeam> {
    painter: CpuPainter,
    presenter: LayeredPresenter<S>,
    logged_needs_gpu: u16,
    active_degraded: Option<NeedsGpu>,
    /// This frame when the app paints its own picture (see [`Self::record`]).
    scene: SceneFrame,
    /// Whether [`Self::scene`] is what to paint, rather than the elements' instances alone, and
    /// after that whether the window shows it.
    own_scene: bool,
    /// What the last scene was painted over and with: how many instances the elements drew under
    /// it, and the epoch of the text system, which a font that comes late moves on.
    under: (usize, u64),
    /// How many instances the last picture had.
    painted: usize,
    /// Nothing new was shown since the last rest.
    rested: bool,
}

#[cfg(any(target_os = "windows", test))]
impl<S: LayeredSeam> CpuPaintEngine<S> {
    pub(crate) fn new(seam: S, threads: usize) -> Self {
        Self {
            painter: CpuPainter::new(threads),
            presenter: LayeredPresenter::new(seam),
            logged_needs_gpu: 0,
            active_degraded: None,
            scene: SceneFrame::default(),
            own_scene: false,
            under: (0, 0),
            painted: 0,
            rested: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn presenter(&self) -> &LayeredPresenter<S> {
        &self.presenter
    }

    pub(crate) fn active_degraded(&self) -> Option<NeedsGpu> {
        self.active_degraded
    }

    /// How many instances the last picture had, those the app painted itself among them.
    pub(crate) fn painted(&self) -> usize {
        self.painted
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn invalidate_full(&mut self) {
        self.presenter.invalidate_full();
    }

    /// Frees the retained DIB buffer and forgets painter tile hashes when the overlay hides.
    pub(crate) fn on_hide(&mut self) {
        self.presenter.release_surface();
        self.painter.forget();
        self.scene = SceneFrame::default();
    }

    /// Lists the frame an app with `OverlaySpec::scene_paint` paints itself, for the
    /// [`Self::paint_and_present`] that follows. Returns whether it asks for another frame.
    pub(crate) fn record(&mut self, app: &mut dyn super::app::OverlayApp, size: (u32, u32)) -> bool {
        let rt = app.rt();
        let under = (rt.instances.len(), rt.text.text_epoch());
        self.scene.stands = self.own_scene
            && self.under == under
            && self.presenter.shows(size)
            && self.painter.began_with(&rt.instances, size, rt.text.atlas.resets());
        self.under = under;
        let again = app.paint_scene(&mut self.scene, size);
        self.own_scene = again.is_some();
        again.unwrap_or(false)
    }

    /// Shrinks what painting keeps between frames to what recent frames used, while the overlay
    /// goes on drawing.
    pub(crate) fn trim_unused(&mut self, rt: &mut RuntimeCore) {
        self.painter.trim_unused(&mut rt.text.atlas.resident_caches);
    }

    /// Gives back what painting needed and the frame on screen does not, once the overlay rests:
    /// tile, layer and mask scratch, and cached layers the last frame did not draw. Keeps the tile
    /// hashes, so the next frame repaints only what changed. `all` drops those too. A page of a few
    /// glyphs folds to the columns they lie in.
    pub(crate) fn give_back(&mut self, all: bool, rt: &mut RuntimeCore) {
        if self.painter.give_back(all, &mut rt.text.atlas.resident_caches) {
            rt.invalidate();
        }
        rt.text.atlas.fold();
        self.rested = true;
        self.scene.rest();
    }

    /// Re-presents the already-painted DIB at `alpha` during `Presence::FadingOut` (or restores
    /// `255` on cancel) without repainting `CpuPainter`.
    pub(crate) fn present_fade(
        &mut self,
        hwnd: isize,
        origin: (i32, i32),
        alpha: u8,
    ) -> Result<bool, String> {
        self.presenter.present_fade(hwnd, origin, alpha)
    }

    fn note_logged_bit(mask: &mut u16, reason: NeedsGpu) -> bool {
        let bit = needs_gpu_bit(reason);
        let first = (*mask & bit) == 0;
        *mask |= bit;
        first
    }

    /// Paints `rt` into the retained premultiplied BGRA surface (`clear = [0.0; 4]`, `lcd = false`)
    /// and presents through `LayeredPresenter`. Never hands over to the GPU on `NeedsGpu`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn paint_and_present(
        &mut self,
        name: &str,
        hwnd: isize,
        origin: (i32, i32),
        size: (u32, u32),
        alpha: u8,
        rt: &mut RuntimeCore,
    ) -> CpuPaintOutcome {
        let has_presented = self.presenter.has_presented();
        let initial = !has_presented;
        rt.text.atlas.unfold();
        self.painter.fill_masks(&mut rt.text.atlas);
        // Set again once the window shows it.
        let own_scene = std::mem::take(&mut self.own_scene);
        let frame = std::mem::take(&mut self.scene);
        let kept = own_scene && frame.kept;
        let instances = if own_scene { &frame.out } else { &rt.instances };
        if !kept {
            self.painted = instances.len();
        }
        let scene = Scene::new(instances, &rt.text.atlas, &rt.images, size, [0.0; 4])
            .lcd(false)
            .srgb_blend(rt.srgb_blend())
            .fade_stops(rt.fade_stops())
            .backdrop_filters(rt.backdrop_filters())
            .native_surfaces(!rt.surfaces.is_empty())
            .compositor(false)
            .font_smoothing(rt.font_smoothing());
        let paint_step = {
            let (pixels, stride, reallocated) = match self.presenter.ensure_surface(size) {
                Ok(surf) => surf,
                Err(error) => return CpuPaintOutcome::SeamFailed { error, initial },
            };
            if reallocated {
                self.painter.forget();
            }
            let mut target = Target::with_stride(pixels, size.0, size.1, stride);
            let painted = if kept { Ok(Painted::default()) } else { self.painter.paint(&scene, &mut target) };
            let res = match painted {
                Ok(painted) => Ok((painted, self.active_degraded.filter(|_| kept), None)),
                Err(why) => match classify_needs_gpu(why, has_presented) {
                    NeedsGpuAction::DegradedPaint(reason) => {
                        let first = Self::note_logged_bit(&mut self.logged_needs_gpu, reason);
                        if first {
                            let msg = format!(
                                "overlay {name} on CPU renderer degraded GPU-only feature {reason:?}; \
                                 check Cx::renderer_kind() to adapt or use RendererKind::Gpu"
                            );
                            eprintln!("rune: {msg}");
                            rune_core::diagnostic::emit(
                                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                                rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                                Some(name),
                                &msg,
                            );
                        }
                        let degraded_scene = scene.degraded(true);
                        match self.painter.paint(&degraded_scene, &mut target) {
                            Ok(painted) => Ok((painted, Some(reason), first.then_some(reason))),
                            Err(why2) => Err(why2),
                        }
                    }
                    NeedsGpuAction::HoldPreviousFrame(reason)
                    | NeedsGpuAction::UnavailableFrameOne(reason) => Err(reason),
                },
            };
            if res.is_ok() {
                self.painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
                let captures = rt.take_frame_captures();
                if !captures.is_empty() {
                    crate::frame::capture::capture_cpu_buffer(
                        pixels,
                        size,
                        stride,
                        rt.env.scale,
                        captures,
                        &mut |id, r| rt.answer_frame_capture(id, r),
                    );
                }
            }
            res
        };
        let (painted, degraded, newly_logged) = match paint_step {
            Ok(ok) => ok,
            Err(reason) => return self.handle_non_degradable(name, reason),
        };
        self.active_degraded = degraded;
        // A callback waiting for this frame needs a present to follow. One with nothing to change
        // presents nothing on its own.
        if painted.rects.is_empty() && rt.has_pending_after_presented() {
            self.presenter.invalidate_full();
        }
        let shown = self.presenter.present_frame(hwnd, origin, size, alpha, &painted.rects);
        self.own_scene = own_scene && shown.is_ok();
        // No rest follows a frame that shows nothing new after the last one.
        self.rested &= !matches!(shown, Ok(true));
        if self.rested {
            rt.text.atlas.fold();
        }
        // The lists stay for the next frame of a motion, and after a frame that was presented until
        // the rest it brings about. Any other frame brings about none.
        if frame.again || matches!(shown, Ok(true)) {
            self.scene = frame;
        }
        match shown {
            Ok(true) => CpuPaintOutcome::Presented { degraded, newly_logged },
            Ok(false) => CpuPaintOutcome::Unchanged { degraded },
            Err(error) => CpuPaintOutcome::SeamFailed { error, initial },
        }
    }

    fn handle_non_degradable(&mut self, name: &str, reason: NeedsGpu) -> CpuPaintOutcome {
        let first = Self::note_logged_bit(&mut self.logged_needs_gpu, reason);
        if first {
            let msg = format!(
                "overlay {name} on CPU renderer hit non-degradable GPU-only feature {reason:?}; \
                 switch to RendererKind::Gpu or avoid {reason:?} on CPU overlays"
            );
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                Some(name),
                &msg,
            );
        }
        if self.presenter.has_presented() {
            CpuPaintOutcome::HeldPreviousFrame { reason, newly_logged: first }
        } else {
            CpuPaintOutcome::FrameOneUnavailable {
                reason,
                message: format!(
                    "CPU overlay cannot render frame 1: {reason:?} requires RendererKind::Gpu"
                ),
            }
        }
    }
}

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod tests;
