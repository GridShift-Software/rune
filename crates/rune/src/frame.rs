pub(crate) mod after_presented;
pub(crate) mod capture;
pub(crate) mod clock;
pub(crate) mod compositor;
pub(crate) mod encoded;
pub(crate) mod host_clock;
pub(crate) mod host_step;
#[cfg(feature = "frame-profile")]
pub(crate) mod live_log;
pub(crate) mod present_time;
pub(crate) mod presented;
#[cfg(any(
    target_os = "macos",
    target_os = "android",
    target_os = "windows",
    all(test, not(target_arch = "wasm32")),
))]
pub(crate) mod present_worker;
pub(crate) mod profile;
pub(crate) mod stage;
pub(crate) mod surface_stats;

/// How long a window's first frame waits at most for the fonts of its letters.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(crate) const LETTERS_WAIT: std::time::Duration = std::time::Duration::from_millis(200);
