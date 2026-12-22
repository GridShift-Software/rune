//! Non-generic [`RuntimeCore`] construction, shared by every [`Runtime<S>::with_text`] call.
use super::*;

impl RuntimeCore {
    pub(super) fn new(viewport: (f32, f32), env: Env, text: TextSystem) -> Self {
        Self::new_inner(viewport, env, text, false)
    }

    /// Creates an isolated scratch runtime for idle-time input warmup: sets `wall_start` so
    /// time-based input paths match live hosts, omits global media `headless_reset()`, and
    /// leaves `HeadlessForegroundLease` unarmed.
    #[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), test))]
    pub(in crate::runtime) fn new_scratch(viewport: (f32, f32), env: Env, text: TextSystem) -> Self {
        Self::new_inner(viewport, env, text, true)
    }

    #[allow(unsafe_code)]
    fn new_inner(viewport: (f32, f32), env: Env, text: TextSystem, scratch: bool) -> Self {
        let mut core = std::mem::MaybeUninit::uninit();
        // SAFETY: `init_inner` writes every field of the storage it is given.
        unsafe {
            Self::init_inner(core.as_mut_ptr(), viewport, env, text, scratch);
            core.assume_init()
        }
    }

    /// Writes each field where it stays. Built as one value, the core stood on the stack twice
    /// (once whole, once in parts), and a launch paid 100 KiB of stack for it that no later work
    /// reaches down to.
    ///
    /// # Safety
    /// As [`Self::init_at`].
    #[allow(unsafe_code)]
    #[inline(never)]
    unsafe fn init_inner(dst: *mut Self, viewport: (f32, f32), env: Env, text: TextSystem, scratch: bool) {
        macro_rules! write_fields {
            ($($field:ident: $value:expr),* $(,)?) => {
                // A field added to `RuntimeCore` fails this pattern.
                #[allow(dead_code)]
                fn every_field_is_written(core: RuntimeCore) {
                    let RuntimeCore { $($field: _),* } = core;
                }
                // SAFETY: the caller guarantees `dst` is valid for writes and aligned. Each field
                // is written once, and nothing reads or drops what was there.
                unsafe { $(std::ptr::addr_of_mut!((*dst).$field).write($value);)* }
            };
        }
        if !scratch {
            crate::frame::profile::install_text_hook();
            crate::tooling::perf_warn::warm();
            #[cfg(feature = "media")]
            {
                crate::recorder::headless_reset();
                crate::video::headless_reset();
            }
        }
        let mut scene = Scene::new();
        scene.set_pixel_scale(env.scale);
        let host = window_requests::HostState::new(viewport, &env);
        let mut edit = caret::TextInputState::new();
        if scratch {
            edit.set_preserve_shared_input_pool(true);
        }
        write_fields! {
            env: env,
            viewport: viewport,
            t: 0.0,
            clock: 0.0,
            time_scale: 1.0,
            reduced_motion: false,
            track_marks: false,
            animating: false,
            settled: false,
            transparent: false,
            instances: Vec::new(),
            marks: Vec::new(),
            surfaces: Vec::new(),
            tree: types::TreeState::new(),
            hit: hit::HitState::new(),
            motion: tracks::MotionState::new(),
            scroll: requests::ScrollTables::new(),
            paint: paint_state::PaintState::new(),
            scene: scene,
            images: Default::default(),
            text: text,
            pointer: capture::PointerState::new(),
            kbd: focus_machine::KeyboardState::new(),
            commit: commit::CommitState::new(),
            edit: edit,
            frame: timer_wake::FrameState::new(),
            host: host,
            ime_area: None,
            copy_request: None,
            shell_request: None,
            quit_consent: None,
            wall_start: scratch.then(crate::time::now),
            events: Vec::new(),
            stats: FrameStats::default(),
            ambient: None,
            double_click_interval: 0.5,
            help_delay: 0.5,
            _core_end: CoreEnd,
        }
    }

    /// Initializes a fresh `RuntimeCore` directly at `dst` inside non-generic code so
    /// `Runtime::<S>::boxed` never passes a ~58 KB `RuntimeCore` value through `S`-generic stack
    /// frames.
    ///
    /// # Safety
    /// `dst` must be valid for writes of `RuntimeCore`, properly aligned, and point to
    /// uninitialized (or previously dropped) storage.
    #[allow(unsafe_code)]
    pub(super) unsafe fn init_at(dst: *mut Self, viewport: (f32, f32), env: Env, text: TextSystem) {
        // SAFETY: caller guarantees `dst` is valid for writes and properly aligned for `RuntimeCore`.
        unsafe { Self::init_inner(dst, viewport, env, text, false) };
    }

    pub(crate) fn configure_core(&mut self, core: crate::app::config::CoreConfig) {
        let crate::app::config::CoreConfig {
            in_window_popup_menus,
            modifier_keys,
            media_keys,
            keymap,
            tab_visits_controls,
            srgb_blend,
            font_smoothing,
            respect_user_font_smoothing,
            color_fonts,
            ui_fallback_faces,
            emoji_family,
            script_fallbacks,
            family_features,
            lazy_pua_fonts,
            max_native_materials,
            wheel_glide,
            wheel_curve,
            wheel_line,
            trackpad_momentum,
            test_id_attribute,
            dev_stats,
            scene_setup,
            recover_panics,
            capture_panic_location,
            strict_keys,
        } = core;
        self.commit.panic.set_enabled(recover_panics);
        self.commit.panic.set_capture_location(capture_panic_location);
        self.commit.set_strict_keys(strict_keys);
        self.set_in_window_popup_menus(in_window_popup_menus);
        self.set_modifier_keys(modifier_keys);
        self.set_media_keys(media_keys);
        if let Some(km) = keymap { self.set_keymap(km); }
        self.set_tab_visits_controls(tab_visits_controls);
        self.set_srgb_blend(srgb_blend);
        self.set_respect_user_font_smoothing(respect_user_font_smoothing);
        self.set_font_smoothing(font_smoothing);
        self.set_color_fonts(color_fonts);
        self.text.set_ui_fallback_faces(ui_fallback_faces);
        if let Some(emoji) = emoji_family {
            self.set_emoji_family(Some(&emoji));
        }
        if !script_fallbacks.is_empty() {
            self.set_script_fallback_map(script_fallbacks);
        }
        if !family_features.is_empty() {
            self.set_family_features_map(family_features);
        }
        for batch in lazy_pua_fonts {
            crate::text::register_lazy_pua_fonts(batch);
        }
        self.set_max_native_materials(max_native_materials);
        self.set_wheel_glide(wheel_glide);
        self.set_wheel_curve(wheel_curve);
        self.set_wheel_line(wheel_line);
        if let Some(on) = trackpad_momentum {
            self.set_trackpad_momentum(on);
        }
        self.host.test_id_attribute = test_id_attribute;
        self.host.set_app_stats(dev_stats);
        if let Some(setup) = scene_setup {
            self.frame.merge_scene_setup(setup);
        }
    }

    /// Effective HTML attribute name for `El::test_id` (`App::test_id_attribute`, default `"data-testid"`).
    #[inline]
    pub(crate) fn test_id_attribute(&self) -> &str {
        self.host.test_id_attribute.as_deref().unwrap_or(crate::app::DEFAULT_TEST_ID_ATTRIBUTE)
    }
}
