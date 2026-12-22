use std::cell::Cell;

use super::*;
use crate::color::Color;
use crate::memo::memo;
use crate::overlay::options::OverlayOptions;
use crate::overlay::OverlaySpec;
use crate::render::cpu_boot::{NeedsGpu, attach_text};
use crate::render::{Instance, KIND_BACKDROP_BLUR, KIND_EFFECT, KIND_RECT, LayerSpec, NO_CLIP};
use crate::runtime::{Cx, Env, Runtime};
use crate::text::FontSmoothing;
use crate::{El, WindowBackdrop, el};

#[cfg(target_os = "windows")]
use crate::platform::win32::backdrop::{BackdropSeam, BackdropTracker, MIN_BACKDROP_BUILD, windows_supported_mask};
#[cfg(all(test, not(target_os = "windows")))]
use crate::platform::win32_backdrop::{BackdropSeam, BackdropTracker, MIN_BACKDROP_BUILD, windows_supported_mask};

#[cfg(target_os = "windows")]
use crate::platform::win32::layered::{BlendSpec, DibHeaderSpec, LayeredSeam, LayeredUpdate, ULW_ALPHA};
#[cfg(all(test, not(target_os = "windows")))]
use crate::platform::win32_layered::{BlendSpec, DibHeaderSpec, LayeredSeam, LayeredUpdate, ULW_ALPHA};

#[derive(Default)]
struct TestLayeredSeam {
    created: Vec<DibHeaderSpec>,
    updates: Vec<(isize, LayeredUpdate)>,
    last_pixels: Vec<u8>,
    fail_create: Option<String>,
    fail_update: Option<String>,
    /// Like `fail_update`, for a test to set while an engine holds the seam.
    broken: std::rc::Rc<Cell<bool>>,
}

struct TestSurface {
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

impl LayeredSeam for TestLayeredSeam {
    type Surface = TestSurface;

    fn create_surface(&mut self, header: DibHeaderSpec) -> Result<Self::Surface, String> {
        self.created.push(header);
        if let Some(err) = &self.fail_create {
            return Err(err.clone());
        }
        let (width, height) = header.dimensions();
        Ok(TestSurface {
            width,
            height,
            pixels: vec![0u8; width as usize * height as usize * 4],
        })
    }

    fn surface_pixels<'a>(&self, surface: &'a mut Self::Surface) -> (&'a mut [u8], usize) {
        let stride = surface.width as usize * 4;
        (&mut surface.pixels, stride)
    }

    fn surface_size(&self, surface: &Self::Surface) -> (u32, u32) {
        (surface.width, surface.height)
    }

    fn update_layered(
        &mut self,
        hwnd: isize,
        surface: &Self::Surface,
        update: LayeredUpdate,
    ) -> Result<(), String> {
        self.updates.push((hwnd, update));
        self.last_pixels = surface.pixels.clone();
        if self.broken.get() {
            return Err("broken".into());
        }
        if let Some(err) = &self.fail_update {
            return Err(err.clone());
        }
        Ok(())
    }
}

#[derive(Default)]
struct RecordingBackdropSeam {
    backdrop_calls: Vec<(isize, i32)>,
    dark_calls: Vec<(isize, bool)>,
    nc_rendering_calls: Vec<(isize, i32)>,
}

impl BackdropSeam for RecordingBackdropSeam {
    fn set_system_backdrop(&mut self, hwnd: isize, value: i32) -> i32 {
        self.backdrop_calls.push((hwnd, value));
        0
    }
    fn set_immersive_dark_mode(&mut self, hwnd: isize, dark: bool) -> i32 {
        self.dark_calls.push((hwnd, dark));
        0
    }
    fn set_nc_rendering_policy(&mut self, hwnd: isize, policy: i32) -> i32 {
        self.nc_rendering_calls.push((hwnd, policy));
        0
    }
}

#[test]
fn selection_policy_covers_platforms_compositor_and_one_shot_failure() {
    // Default RendererKind::Gpu always stays on GPU everywhere.
    for target in [OverlayTarget::Windows, OverlayTarget::MacOs, OverlayTarget::Linux, OverlayTarget::Other] {
        assert_eq!(
            select_overlay_backend(target, RendererKind::Gpu, false, false),
            OverlayBackendChoice::Gpu
        );
        assert_eq!(
            select_overlay_backend(target, RendererKind::Gpu, false, false).renderer_kind(),
            RendererKind::Gpu
        );
    }

    // Windows opt-in enters CPU layered only when no compositor and no prior failure.
    let win_cpu = select_overlay_backend(OverlayTarget::Windows, RendererKind::Cpu, false, false);
    assert_eq!(win_cpu, OverlayBackendChoice::WindowsCpuLayered);
    assert!(win_cpu.is_cpu_layered());
    assert_eq!(win_cpu.renderer_kind(), RendererKind::Cpu);

    // Compositor overrides RendererKind::Cpu back to GPU.
    let comp = select_overlay_backend(OverlayTarget::Windows, RendererKind::Cpu, true, false);
    assert_eq!(comp, OverlayBackendChoice::GpuCompositorOverride);
    assert!(!comp.is_cpu_layered());
    assert_eq!(comp.renderer_kind(), RendererKind::Gpu);

    // Prior Win32 layered setup failure sticks on GPU for the rest of the overlay lifetime.
    let failed = select_overlay_backend(OverlayTarget::Windows, RendererKind::Cpu, false, true);
    assert_eq!(failed, OverlayBackendChoice::GpuAfterLayeredFailure);
    assert!(!failed.is_cpu_layered());
    assert_eq!(failed.renderer_kind(), RendererKind::Gpu);

    // Non-Windows platforms ignore RendererKind::Cpu cleanly in Step 1.
    for target in [OverlayTarget::MacOs, OverlayTarget::Linux, OverlayTarget::Other] {
        let choice = select_overlay_backend(target, RendererKind::Cpu, false, false);
        assert_eq!(choice, OverlayBackendChoice::GpuPlatformUnsupported);
        assert!(!choice.is_cpu_layered());
        assert_eq!(choice.renderer_kind(), RendererKind::Gpu);
    }
}

#[test]
fn an_asked_rest_waits_for_a_held_frame_and_starts_over_once_most_of_the_view_is_gone() {
    let cases = [
        ("less than half is left", (false, 100, 49), AskedRest::StartsOver),
        ("all of it is gone", (false, 1, 0), AskedRest::StartsOver),
        ("half is left", (false, 100, 50), AskedRest::GivesBack),
        ("as before", (false, 40, 40), AskedRest::GivesBack),
        ("nothing was drawn yet", (false, 0, 0), AskedRest::GivesBack),
        ("a frame waits, and may show less", (true, 40, 40), AskedRest::WaitsForFrame),
        ("a frame waits for a view that went", (true, 100, 10), AskedRest::WaitsForFrame),
    ];
    for (name, (frame_waits, most, painted), next) in cases {
        assert_eq!(asked_rest(frame_waits, most, painted), next, "{name}");
    }
}

#[test]
fn overlay_spec_renderer_defaults_to_gpu_and_builder_sets_cpu() {
    let default_cfg: OverlaySpec<()> = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el());
    assert_eq!(default_cfg.renderer, RendererKind::Gpu);
    assert!(default_cfg.renderer.is_gpu());
    assert!(!default_cfg.renderer.is_cpu());

    let cpu_cfg = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el())
        .options(OverlayOptions::default())
        .renderer(RendererKind::Cpu);
    assert_eq!(cpu_cfg.renderer, RendererKind::Cpu);
    assert!(cpu_cfg.renderer.is_cpu());
    assert!(!cpu_cfg.renderer.is_gpu());
}

#[test]
fn overlay_spec_cpu_paint_threads_defaults_to_automatic_and_clamps() {
    let default_cfg: OverlaySpec<()> = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el());
    assert_eq!(default_cfg.cpu_paint_threads, None);
    let one = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el()).cpu_paint_threads(1);
    assert_eq!(one.cpu_paint_threads, Some(1));
    let none = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el()).cpu_paint_threads(0);
    assert_eq!(none.cpu_paint_threads, Some(1));
    let many = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el()).cpu_paint_threads(16);
    assert_eq!(many.cpu_paint_threads, Some(4));
}

#[test]
fn cpu_only_is_off_by_default_and_the_builder_turns_it_on() {
    let default_cfg: OverlaySpec<()> = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el());
    assert!(!default_cfg.options.cpu_only);
    let strict = OverlaySpec::new("hud", (200.0, 80.0), |_: &(), _| el())
        .options(OverlayOptions::default())
        .renderer(RendererKind::Cpu)
        .cpu_only();
    assert!(strict.options.cpu_only);
}

#[test]
fn default_gpu_overlay_makes_zero_layered_setup_and_leaves_core_gpu_path_unchanged() {
    let spec = crate::tooling::AppSpec::new("host", (300.0, 200.0), || (), |_, _| el());
    let (overlay, handle) = crate::overlay::app::Overlay::new(
        OverlaySpec::new("gpu-default", (240.0, 80.0), |_: &(), _| el()),
        (),
        &spec,
    );
    assert_eq!(overlay.core.requested_renderer, RendererKind::Gpu);
    assert_eq!(overlay.rt.core().renderer_kind(), RendererKind::Gpu);
    assert!(overlay.core.gpu.is_none());
    assert!(overlay.core.renderer.is_none());
    assert!(handle.surface_description().is_none());
    #[cfg(target_os = "windows")]
    assert!(!overlay.core.has_cpu());
}

#[test]
fn cpu_overlay_window_backdrop_always_reports_none_and_makes_zero_dwm_calls() {
    let mut tracker = BackdropTracker::default();
    let mut seam = RecordingBackdropSeam::default();
    for requested in [
        WindowBackdrop::None,
        WindowBackdrop::Mica,
        WindowBackdrop::MicaAlt,
        WindowBackdrop::Acrylic,
        WindowBackdrop::Blur,
    ] {
        let inputs = cpu_backdrop_inputs(requested, Some(MIN_BACKDROP_BUILD));
        assert_eq!(windows_supported_mask(inputs), 0, "CPU overlay must report 0 supported backdrops");
        let outcome = tracker.sync(0x9999, inputs, true, true, Some(true), &mut seam);
        assert_eq!(outcome.active, WindowBackdrop::None);
    }
    assert!(seam.backdrop_calls.is_empty(), "CPU overlay must never call DwmSetWindowAttribute");
    assert!(seam.dark_calls.is_empty());
    assert!(
        seam.nc_rendering_calls.is_empty(),
        "CPU overlay must never call DwmSetWindowAttribute(DWMWA_NCRENDERING_POLICY)",
    );
}

#[test]
fn cx_renderer_kind_defaults_to_gpu_invalidates_memos_and_clear_chrome_resets() {
    struct State {
        seen: Cell<RendererKind>,
        cleared: Cell<RendererKind>,
        memo_runs: Cell<u32>,
        view_runs: Cell<u32>,
    }
    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.view_runs.set(s.view_runs.get() + 1);
        let kind = cx.renderer_kind();
        s.seen.set(kind);
        let mut sub = cx.core.clone();
        sub.clear_chrome();
        s.cleared.set(sub.renderer_kind());
        memo("card", (), || {
            s.memo_runs.set(s.memo_runs.get() + 1);
            if kind.is_cpu() {
                el().size(40.0, 20.0).fill(Color::WHITE)
            } else {
                el().size(40.0, 20.0).fill(Color::WHITE).blur(6.0)
            }
        })
    }
    let mut rt = Runtime::new(
        State {
            seen: Cell::new(RendererKind::Cpu),
            cleared: Cell::new(RendererKind::Cpu),
            memo_runs: Cell::new(0),
            view_runs: Cell::new(0),
        },
        view,
        (120.0, 60.0),
        Env::default(),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.seen.get(), RendererKind::Gpu);
    assert_eq!(rt.state.cleared.get(), RendererKind::Gpu);
    assert_eq!(rt.state.view_runs.get(), 1);
    assert_eq!(rt.state.memo_runs.get(), 1);

    // Re-setting same value is a no-op.
    rt.set_renderer_kind(RendererKind::Gpu);
    rt.frame(0.0);
    assert_eq!(rt.state.view_runs.get(), 1);
    assert_eq!(rt.state.memo_runs.get(), 1);

    // Switching to Cpu rebuilds both view and memo, while clear_chrome still resets to Gpu.
    rt.set_renderer_kind(RendererKind::Cpu);
    rt.frame(0.0);
    assert_eq!(rt.state.seen.get(), RendererKind::Cpu);
    assert_eq!(rt.state.cleared.get(), RendererKind::Gpu);
    assert_eq!(rt.state.view_runs.get(), 2);
    assert_eq!(rt.state.memo_runs.get(), 2);

    // Switching back to Gpu invalidates again.
    rt.set_renderer_kind(RendererKind::Gpu);
    rt.frame(0.0);
    assert_eq!(rt.state.seen.get(), RendererKind::Gpu);
    assert_eq!(rt.state.view_runs.get(), 3);
    assert_eq!(rt.state.memo_runs.get(), 3);
}

#[test]
fn needs_gpu_classification_covers_every_degradable_and_non_degradable_variant() {
    let degradable = [
        NeedsGpu::LinearBlend,
        NeedsGpu::NativeSurface,
        NeedsGpu::LayerBlur,
        NeedsGpu::ElementShader,
        NeedsGpu::TurnedLayer,
        NeedsGpu::BackdropBlur,
        NeedsGpu::Effect,
    ];
    for why in degradable {
        assert_eq!(classify_needs_gpu(why, false), NeedsGpuAction::DegradedPaint(why));
        assert_eq!(classify_needs_gpu(why, true), NeedsGpuAction::DegradedPaint(why));
        assert!(format_surface_description(Some(why)).contains("degraded:"));
    }

    let non_degradable = [
        NeedsGpu::SlugText,
        NeedsGpu::OutlineGlyph,
        NeedsGpu::UnknownKind,
        NeedsGpu::Target,
    ];
    for why in non_degradable {
        assert_eq!(classify_needs_gpu(why, false), NeedsGpuAction::UnavailableFrameOne(why));
        assert_eq!(classify_needs_gpu(why, true), NeedsGpuAction::HoldPreviousFrame(why));
    }
}

#[test]
fn engine_paints_degradable_gpu_features_live_and_clears_degraded_status_when_gone() {
    let mut rt = Runtime::new(
        true,
        |blurred: &bool, _| {
            let card = el().size(48.0, 24.0).fill(Color { r: 0.2, g: 0.5, b: 0.9, a: 0.8 });
            el().w_full().h_full().child(if *blurred { card.blur(6.0) } else { card })
        },
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().transparent = true;
    attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);

    let mut engine = CpuPaintEngine::new(TestLayeredSeam::default(), 1);
    // Frame 1 has El::blur -> LayerBlur (degradable): paints live, logs once, reports degraded.
    let out = engine.paint_and_present("test", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert_eq!(
        out,
        CpuPaintOutcome::Presented {
            degraded: Some(NeedsGpu::LayerBlur),
            newly_logged: Some(NeedsGpu::LayerBlur),
        }
    );
    assert_eq!(
        format_surface_description(engine.active_degraded()),
        "CpuPainter (Win32 layered, degraded: LayerBlur)"
    );
    // Transparent background corner (outside 48x24 card in 64x32 target) stayed zero alpha;
    // premultiplied BGRA invariant holds everywhere.
    let px = &engine.presenter().seam().last_pixels;
    let corner = ((28 * 64 + 60) * 4) as usize;
    assert_eq!(&px[corner..corner + 4], &[0, 0, 0, 0]);
    for p in px.as_chunks::<4>().0 {
        assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3], "premul BGRA violated: {p:?}");
    }

    // Removing the blur returns to non-degraded CpuPainter.
    rt.state = false;
    rt.invalidate();
    rt.settle_all();
    rt.frame(0.0);
    let out = engine.paint_and_present("test", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out, CpuPaintOutcome::Presented { degraded: None, newly_logged: None } | CpuPaintOutcome::Unchanged { degraded: None }));
    assert_eq!(format_surface_description(engine.active_degraded()), "CpuPainter (Win32 layered, ULW_ALPHA)");

    // Test every other degradable GPU-only construct directly on instances:
    // 1. TurnedLayer (non-90 degree rotation)
    let card_inst = Instance {
        rect: [8.0, 4.0, 24.0, 16.0],
        radii: [0.0; 4],
        fill: Color::WHITE.premul_srgb(1.0),
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    let mut turned = Instance::begin_layer([0.0, 0.0, 64.0, 32.0], NO_CLIP, LayerSpec::default());
    turned.border[1] = 0.5; // ~28.6 deg
    rt.core_mut().instances = vec![turned, card_inst, Instance::end_layer()];
    let out = engine.paint_and_present("test", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out, CpuPaintOutcome::Presented { degraded: Some(NeedsGpu::TurnedLayer), .. } | CpuPaintOutcome::Unchanged { degraded: Some(NeedsGpu::TurnedLayer) }));
    assert_eq!(engine.active_degraded(), Some(NeedsGpu::TurnedLayer));

    // 2. Nested BackdropBlur inside a layer
    let blur_inst = Instance {
        rect: [4.0, 4.0, 32.0, 20.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [6.0, KIND_BACKDROP_BLUR, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    };
    rt.core_mut().instances = vec![
        Instance::begin_layer([0.0, 0.0, 64.0, 32.0], NO_CLIP, LayerSpec::default()),
        card_inst,
        blur_inst,
        Instance::end_layer(),
    ];
    let out = engine.paint_and_present("test", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out, CpuPaintOutcome::Presented { degraded: Some(NeedsGpu::BackdropBlur), .. } | CpuPaintOutcome::Unchanged { degraded: Some(NeedsGpu::BackdropBlur) }));
    assert_eq!(engine.active_degraded(), Some(NeedsGpu::BackdropBlur));

    // 3. LinearBlend (srgb_blend == false)
    rt.core_mut().instances = vec![card_inst];
    rt.core_mut().set_srgb_blend(false);
    let out = engine.paint_and_present("test", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out, CpuPaintOutcome::Presented { degraded: Some(NeedsGpu::LinearBlend), .. } | CpuPaintOutcome::Unchanged { degraded: Some(NeedsGpu::LinearBlend) }));
    assert_eq!(engine.active_degraded(), Some(NeedsGpu::LinearBlend));
    rt.core_mut().set_srgb_blend(true);

    // 4. Effect instance (with compositor == false it is ignored cleanly; check with plain card)
    let effect_inst = Instance { params: [0.0, KIND_EFFECT, 0.0, 1.0], ..card_inst };
    rt.core_mut().instances = vec![effect_inst, card_inst];
    let out = engine.paint_and_present("test", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out, CpuPaintOutcome::Presented { degraded: None, .. } | CpuPaintOutcome::Unchanged { degraded: None }));
}

#[test]
fn engine_handles_non_degradable_needs_gpu_on_frame_one_and_mid_session() {
    // Frame 1 non-degradable (SlugText): fails Availability::Unavailable, never presents blank.
    let mut rt = Runtime::new(
        (),
        |_, _| el().size(40.0, 20.0).fill(Color::WHITE),
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().set_font_smoothing(FontSmoothing::Slug);
    rt.frame(0.0);
    let mut engine = CpuPaintEngine::new(TestLayeredSeam::default(), 1);
    let out = engine.paint_and_present("slug-overlay", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out, CpuPaintOutcome::FrameOneUnavailable { reason: NeedsGpu::SlugText, .. }));
    assert!(engine.presenter().seam().updates.is_empty(), "must never present a blank window on frame 1 failure");

    // Mid-session non-degradable: paints frame 1 cleanly, then holds previous frame on SlugText.
    rt.core_mut().set_font_smoothing(FontSmoothing::default());
    rt.frame(0.0);
    let out1 = engine.paint_and_present("slug-overlay", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out1, CpuPaintOutcome::Presented { degraded: None, .. }));
    let updates_after_1 = engine.presenter().seam().updates.len();

    rt.core_mut().set_font_smoothing(FontSmoothing::Slug);
    let out2 = engine.paint_and_present("slug-overlay", 1, (0, 0), (64, 32), 255, rt.core_mut());
    assert_eq!(out2, CpuPaintOutcome::HeldPreviousFrame { reason: NeedsGpu::SlugText, newly_logged: false });
    assert_eq!(engine.presenter().seam().updates.len(), updates_after_1, "must hold previous frame without overwriting");
}

#[test]
fn engine_steady_fade_dpi_hide_and_initial_seam_failure() {
    let mut rt = Runtime::new(
        Color { r: 0.1, g: 0.6, b: 0.9, a: 0.9 },
        |c: &Color, _| el().pin(Some(4.0), Some(4.0), None, None).size(24.0, 16.0).fill(*c),
        (64.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().transparent = true;
    rt.frame(0.0);

    let mut engine = CpuPaintEngine::new(TestLayeredSeam::default(), 1);
    // Frame 1: full present (prcDirty = None), ULW_ALPHA, alpha = 255.
    let out1 = engine.paint_and_present("pill", 42, (10, 20), (64, 32), 255, rt.core_mut());
    assert!(matches!(out1, CpuPaintOutcome::Presented { degraded: None, .. }));
    assert_eq!(engine.presenter().seam().updates[0].1.dirty, None);
    assert_eq!(engine.presenter().seam().updates[0].1.flags, ULW_ALPHA);
    assert_eq!(engine.presenter().seam().updates[0].1.blend, BlendSpec::per_pixel(255));

    // Steady unchanged frame skips UpdateLayeredWindowIndirect.
    let out2 = engine.paint_and_present("pill", 42, (10, 20), (64, 32), 255, rt.core_mut());
    assert!(matches!(out2, CpuPaintOutcome::Unchanged { degraded: None }));
    assert_eq!(engine.presenter().seam().updates.len(), 1);

    // Recolouring card produces a partial prcDirty update without reallocating the DIB.
    rt.state = Color { r: 0.9, g: 0.2, b: 0.3, a: 0.9 };
    rt.invalidate();
    rt.frame(0.0);
    let out3 = engine.paint_and_present("pill", 42, (10, 20), (64, 32), 255, rt.core_mut());
    assert!(matches!(out3, CpuPaintOutcome::Presented { degraded: None, .. }));
    assert_eq!(engine.presenter().seam().created.len(), 1);
    assert!(engine.presenter().seam().updates[1].1.dirty.is_some());

    // Fade-out steps SourceConstantAlpha via present_fade without repainting.
    assert!(engine.present_fade(42, (10, 20), 128).unwrap());
    assert_eq!(engine.presenter().seam().updates[2].1.blend, BlendSpec::per_pixel(128));
    assert_eq!(engine.presenter().seam().updates[2].1.dirty, None);

    // Hide frees the DIB; next show reallocates cleanly.
    engine.on_hide();
    assert!(!engine.presenter().has_surface());

    // Initial seam failure signals fallback cleanly.
    let fail_seam = TestLayeredSeam { fail_update: Some("ERROR_INVALID_PARAMETER".into()), ..Default::default() };
    let mut fail_engine = CpuPaintEngine::new(fail_seam, 1);
    let out_fail = fail_engine.paint_and_present("pill", 42, (0, 0), (64, 32), 255, rt.core_mut());
    assert!(matches!(out_fail, CpuPaintOutcome::SeamFailed { initial: true, .. }));
}

#[test]
fn starting_over_after_a_large_view_keeps_the_picture_and_what_the_small_view_needs() {
    const SIZE: (u32, u32) = (240, 160);
    fn view(lines: &usize, _: &mut Cx<usize>) -> El {
        let text = crate::tok::type_::BODY;
        crate::col().w_full().h_full().fill(Color::BLACK).children((0..*lines).map(|i| {
            crate::text(format!("Line {i} says {}", i * 7919)).key(format!("{i}")).font(text).color(Color::WHITE)
        }))
    }
    let paint = |engine: &mut CpuPaintEngine<TestLayeredSeam>, rt: &mut Runtime<usize>| {
        engine.paint_and_present("page", 1, (0, 0), SIZE, 255, rt.core_mut())
    };
    let start = |lines: usize| {
        let mut rt = Runtime::new(lines, view, (SIZE.0 as f32, SIZE.1 as f32), Env::new(true, 1.0));
        attach_text(&mut rt.core_mut().text.atlas);
        rt.frame(0.0);
        let mut engine = CpuPaintEngine::new(TestLayeredSeam::default(), 1);
        paint(&mut engine, &mut rt);
        (engine, rt)
    };
    let (engine, fresh) = start(1);
    let small = engine.presenter().seam().last_pixels.clone();

    let (mut engine, mut rt) = start(300);
    rt.state = 1;
    rt.invalidate();
    // The lines that go fade out first.
    for _ in 0..3 { rt.frame(2.0); }
    paint(&mut engine, &mut rt);
    assert_eq!(engine.presenter().seam().last_pixels, small);
    assert!(rt.instances.capacity() > fresh.instances.capacity());

    rt.core_mut().release_hidden();
    rt.frame(0.0);
    paint(&mut engine, &mut rt);
    assert_eq!(engine.presenter().seam().last_pixels, small, "no pixel changes");
    assert!(rt.instances.capacity() <= fresh.instances.capacity());
    assert!(rt.text.cached_layout_count() <= fresh.text.cached_layout_count());
    assert_eq!(rt.text.atlas.data.len(), fresh.text.atlas.data.len());
}

#[test]
fn a_resting_overlay_folds_its_glyphs_and_draws_them_again() {
    const SIZE: (u32, u32) = (160, 48);
    fn view(count: &u32, _: &mut Cx<u32>) -> El {
        let line = |key: &'static str, words: String| crate::text(words).key(key).font(crate::tok::type_::BODY).color(Color::WHITE);
        crate::col().w_full().h_full().fill(Color::BLACK).instant_changes().child(line("stays", "12:34".into())).child(line("turns", format!("{count}")))
    }
    let paint = |engine: &mut CpuPaintEngine<TestLayeredSeam>, rt: &mut Runtime<u32>| {
        engine.paint_and_present("clock", 1, (0, 0), SIZE, 255, rt.core_mut());
        engine.presenter().seam().last_pixels.clone()
    };
    let start = || {
        let mut rt = Runtime::new(7, view, (SIZE.0 as f32, SIZE.1 as f32), Env::new(true, 1.0));
        attach_text(&mut rt.core_mut().text.atlas);
        rt.frame(0.0);
        let mut engine = CpuPaintEngine::new(TestLayeredSeam::default(), 1);
        paint(&mut engine, &mut rt);
        (engine, rt)
    };
    let (mut rests, mut resting) = start();
    let (mut goes_on, mut awake) = start();
    let rest = |engine: &mut CpuPaintEngine<TestLayeredSeam>, rt: &mut Runtime<u32>| {
        rt.rest();
        engine.give_back(false, rt.core_mut());
        assert!(rt.text.atlas.data.is_empty(), "the page is folded");
    };
    let mut shown = 7;
    for count in [8, 9, 10, 10] {
        rest(&mut rests, &mut resting);
        let [folded, plain] = [(&mut rests, &mut resting), (&mut goes_on, &mut awake)].map(|(engine, rt)| {
            rt.state = count;
            rt.invalidate();
            rt.frame(0.0);
            paint(engine, rt)
        });
        assert!(folded == plain && plain.chunks_exact(4).any(|pixel| pixel != [0, 0, 0, 255]), "{count}");
        // No rest follows a frame that shows nothing new.
        assert_eq!(resting.text.atlas.data.is_empty(), count == shown, "{count}");
        shown = count;
    }
    // A picture painted anew without a frame of the runtime needs them as well.
    rest(&mut rests, &mut resting);
    rests.painter.forget();
    assert!(paint(&mut rests, &mut resting) == paint(&mut goes_on, &mut awake));
}

#[test]
fn a_scene_may_keep_its_picture_until_something_else_changes() {
    struct Island {
        left: f32,
        still: bool,
        kept: bool,
        dot: bool,
    }
    fn view(s: &Island, _: &mut Cx<Island>) -> El {
        let dot = || el().pin(Some(2.0), Some(2.0), None, None).size(4.0, 4.0).fill(Color::WHITE);
        el().w_full().h_full().instant_changes().instant_entrances().children(s.dot.then(dot))
    }
    fn paint(s: &mut Island, scene: &mut crate::ScenePaint<'_>) -> bool {
        s.kept = s.still && scene.keep();
        if !s.kept {
            scene.rect([s.left, 8.0, 16.0, 16.0], [0.0; 4], [0.0, 0.0, 1.0, 1.0], None, crate::SceneClip::NONE);
        }
        !s.still
    }
    const SIZE: (u32, u32) = (64, 32);
    let host = crate::tooling::AppSpec::new("host", (300.0, 200.0), || (), |_, _| el());
    let spec = OverlaySpec::new("island", (64.0, 32.0), view).renderer(RendererKind::Cpu).scene_paint(paint);
    let (mut overlay, _handle) = crate::overlay::app::Overlay::new(spec, Island { left: 8.0, still: false, kept: false, dot: false }, &host);
    overlay.rt.core_mut().set_viewport((64.0, 32.0), 1.0);
    attach_text(&mut overlay.rt.core_mut().text.atlas);
    let seam = TestLayeredSeam::default();
    let broken = seam.broken.clone();
    let mut engine = CpuPaintEngine::new(seam, 1);
    let draw = |overlay: &mut crate::overlay::app::Overlay<Island>, engine: &mut CpuPaintEngine<TestLayeredSeam>, size: (u32, u32)| {
        overlay.rt.frame(0.0);
        let again = overlay.with_app(|app| engine.record(app, size));
        let presented = match engine.paint_and_present("island", 1, (0, 0), size, 255, overlay.rt.core_mut()) {
            CpuPaintOutcome::Presented { degraded: None, .. } => true,
            CpuPaintOutcome::Unchanged { degraded: None } => false,
            other => panic!("{other:?}"),
        };
        (again, overlay.rt.state.kept, presented)
    };
    let blue = |engine: &CpuPaintEngine<TestLayeredSeam>, x: usize| engine.presenter().seam().last_pixels[(16 * 64 + x) * 4];
    let (moving, painted, kept) = ((true, false, true), (false, false, true), (false, true, false));

    assert_eq!(draw(&mut overlay, &mut engine, SIZE), moving, "the first frame has nothing to keep");
    assert!(engine.scene.out.capacity() > 0, "a rest follows a frame that was presented");
    assert_eq!((blue(&engine, 10), blue(&engine, 50)), (255, 0));
    assert_eq!(engine.painted(), overlay.rt.instances.len() + 1, "the app's own piece counts too");
    // The box moved, yet the app says nothing did: a kept picture isn't painted.
    (overlay.rt.state.still, overlay.rt.state.left) = (true, 40.0);
    assert_eq!(draw(&mut overlay, &mut engine, SIZE), kept);
    overlay.rt.state.still = false;
    assert_eq!(draw(&mut overlay, &mut engine, SIZE), moving);
    assert_eq!((blue(&engine, 10), blue(&engine, 50)), (0, 255));
    engine.give_back(false, overlay.rt.core_mut());
    assert_eq!(engine.scene.out.capacity(), 0, "a rest frees the lists");
    // One that changes no pixel presents nothing, and the last of those has no rest after it.
    assert_eq!(draw(&mut overlay, &mut engine, SIZE), (true, false, false));
    assert!(engine.scene.out.capacity() > 0, "the next frame of the motion fills them again");
    overlay.rt.state.still = true;
    assert_eq!(draw(&mut overlay, &mut engine, SIZE), kept);
    assert_eq!(engine.scene.out.capacity(), 0, "no rest follows this one");

    // An element that comes or goes under the picture has it painted again.
    for dot in [true, false] {
        overlay.rt.state.dot = dot;
        overlay.rt.invalidate();
        assert_eq!(draw(&mut overlay, &mut engine, SIZE), painted, "dot {dot}");
        assert_eq!(engine.presenter().seam().last_pixels[(4 * 64 + 4) * 4 + 3], if dot { 255 } else { 0 });
        assert_eq!(draw(&mut overlay, &mut engine, SIZE), kept, "dot {dot}");
        assert_eq!(engine.painted(), overlay.rt.instances.len() + 1, "a kept picture is as large as it was");
    }
    // So does a font that comes late, which the app's lines may have waited for.
    overlay.rt.core_mut().text.set_emoji_family(Some("No Such Emoji"));
    assert!(!draw(&mut overlay, &mut engine, SIZE).1);
    assert_eq!(draw(&mut overlay, &mut engine, SIZE), kept);
    // So do another size and a window that was hidden.
    assert_eq!(draw(&mut overlay, &mut engine, (60, 32)), painted);
    assert_eq!(draw(&mut overlay, &mut engine, (60, 32)), kept);
    engine.on_hide();
    assert_eq!(draw(&mut overlay, &mut engine, (60, 32)), painted);
    assert_eq!(draw(&mut overlay, &mut engine, (60, 32)), kept);

    // A picture the window never got isn't one to keep.
    (overlay.rt.state.still, overlay.rt.state.left) = (false, 8.0);
    overlay.rt.frame(0.0);
    overlay.with_app(|app| engine.record(app, (60, 32)));
    broken.set(true);
    let failed = engine.paint_and_present("island", 1, (0, 0), (60, 32), 255, overlay.rt.core_mut());
    assert!(matches!(failed, CpuPaintOutcome::SeamFailed { initial: false, .. }));
    broken.set(false);
    overlay.rt.state.still = true;
    overlay.with_app(|app| engine.record(app, (60, 32)));
    assert!(!overlay.rt.state.kept);
}

#[test]
fn a_redraw_asks_for_a_frame_and_updates_nothing() {
    let host = crate::tooling::AppSpec::new("host", (300.0, 200.0), || (), |_, _| el());
    let spec = OverlaySpec::new("island", (64.0, 32.0), |_: &(), _| el()).renderer(RendererKind::Cpu);
    let (overlay, handle) = crate::overlay::app::Overlay::new(spec, (), &host);
    handle.redraw();
    handle.redraw();
    let asked = std::mem::take(&mut *overlay.shared.core.requests.lock().unwrap());
    assert!(asked.redraw && asked.has_pending() && !asked.woken);
    assert!(overlay.shared.updates.lock().unwrap().is_empty(), "an update would run the view");
    handle.close();
    handle.redraw();
    assert!(!overlay.shared.core.requests.lock().unwrap().redraw, "a closed overlay takes no request");
}

#[test]
fn cpu_overlay_subscribes_text_scale_and_repaints_on_system_text_scale_change() {
    let tracked = Cell::new(false);
    let followed = Cell::new(false);
    subscribe_cpu_window(
        &99u32,
        |w| {
            assert_eq!(*w, 99);
            tracked.set(true);
        },
        |w| {
            assert_eq!(*w, 99);
            followed.set(true);
        },
    );
    assert!(tracked.get(), "prepare_cpu must track displays");
    assert!(followed.get(), "prepare_cpu must follow OS text_scale updates");

    let mut rt = Runtime::new(
        Cell::new(0.0f32),
        |seen: &Cell<f32>, cx: &mut Cx<Cell<f32>>| {
            let ts = cx.system_text_scale();
            seen.set(ts);
            el().size(80.0, 32.0).child(
                el().pin(Some(2.0), Some(2.0), None, None)
                    .size((20.0 * ts).round(), 12.0)
                    .fill(Color { r: 0.2, g: 0.7, b: 0.4, a: 1.0 }),
            )
        },
        (80.0, 32.0),
        Env::new(true, 1.0),
    );
    rt.core_mut().transparent = true;
    attach_text(&mut rt.core_mut().text.atlas);
    rt.frame(0.0);
    assert_eq!(rt.state.get(), 1.0);

    let mut engine = CpuPaintEngine::new(TestLayeredSeam::default(), 1);
    let first = engine.paint_and_present("scale-pill", 7, (0, 0), (80, 32), 255, rt.core_mut());
    assert!(matches!(first, CpuPaintOutcome::Presented { degraded: None, .. }));

    rt.set_system_text_scale(1.5);
    rt.frame(1.0);
    assert_eq!(rt.state.get(), 1.5);
    let resized = engine.paint_and_present("scale-pill", 7, (0, 0), (80, 32), 255, rt.core_mut());
    assert!(matches!(resized, CpuPaintOutcome::Presented { degraded: None, .. }));
    assert_eq!(engine.presenter().seam().updates.len(), 2);
}

#[test]
fn overlay_surface_attach_and_detach_sync_render_tier() {
    use crate::RenderTier;
    use crate::overlay::surface::{apply_attached_cpu_renderer, apply_attached_gpu_renderer};

    let host_spec = crate::tooling::AppSpec::new("host", (300.0, 200.0), || (), |_, _| el());
    let (mut overlay, _handle) = crate::overlay::app::Overlay::new(
        OverlaySpec::new("tier-hud", (240.0, 80.0), |_: &(), _| el())
            .options(OverlayOptions::default())
            .release_gpu_when_hidden(),
        (),
        &host_spec,
    );
    assert_eq!(overlay.rt.render_tier(), None);

    // Hardware GPU surface attachment sets both RendererKind::Gpu and RenderTier::HardwareGpu.
    let hw_info = rune_gpu::AdapterInfo {
        name: "NVIDIA GeForce RTX".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::DiscreteGpu, rune_gpu::Backend::Dx12)
    };
    apply_attached_gpu_renderer(overlay.rt.core_mut(), &hw_info);
    assert_eq!(overlay.rt.core().renderer_kind(), RendererKind::Gpu);
    assert_eq!(overlay.rt.render_tier(), Some(RenderTier::HardwareGpu));

    // Hiding a `release_gpu_when_hidden` overlay parks/detaches its surface and clears render_tier.
    overlay.mark_shown_for_test();
    overlay.hide();
    assert_eq!(overlay.rt.render_tier(), None);

    // Software GPU adapter attachment reports RenderTier::SoftwareGpu; surface_refused clears it.
    let sw_info = rune_gpu::AdapterInfo {
        name: "Microsoft Basic Render Driver".into(),
        ..rune_gpu::AdapterInfo::new(rune_gpu::DeviceType::Cpu, rune_gpu::Backend::Dx12)
    };
    apply_attached_gpu_renderer(overlay.rt.core_mut(), &sw_info);
    assert_eq!(overlay.rt.core().renderer_kind(), RendererKind::Gpu);
    assert_eq!(overlay.rt.render_tier(), Some(RenderTier::SoftwareGpu));
    overlay.surface_refused("device lost".into());
    assert_eq!(overlay.rt.render_tier(), None);

    // Windows CPU layered overlay attachment sets both RendererKind::Cpu and RenderTier::SoftwareCpu.
    apply_attached_cpu_renderer(overlay.rt.core_mut());
    assert_eq!(overlay.rt.core().renderer_kind(), RendererKind::Cpu);
    assert_eq!(overlay.rt.render_tier(), Some(RenderTier::SoftwareCpu));
    overlay.layer_output_gone();
    assert_eq!(overlay.rt.render_tier(), None);

    // Closing an attached overlay clears render_tier back to None.
    apply_attached_gpu_renderer(overlay.rt.core_mut(), &hw_info);
    assert_eq!(overlay.rt.render_tier(), Some(RenderTier::HardwareGpu));
    overlay.close_host();
    assert_eq!(overlay.rt.render_tier(), None);

    // A retained overlay (`Release::Keep`) keeps its settled tier across a simple hide.
    let (mut kept, _kept_handle) = crate::overlay::app::Overlay::new(
        OverlaySpec::new("kept-hud", (240.0, 80.0), |_: &(), _| el())
            .options(OverlayOptions::default()),
        (),
        &host_spec,
    );
    apply_attached_gpu_renderer(kept.rt.core_mut(), &hw_info);
    kept.mark_shown_for_test();
    kept.hide();
    assert_eq!(kept.rt.render_tier(), Some(RenderTier::HardwareGpu));
}
