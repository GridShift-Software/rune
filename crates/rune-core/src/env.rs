//! Process environment access. Returns `None`/`false` on browser `wasm32`
//! (`wasm32-unknown-unknown`), where there is no process environment, and keeps `std::env`
//! lookups in one place (including WASI).

/// Reads the UTF-8 environment variable `name`, or `None` if unset, non-UTF-8, or in a browser.
pub fn var(name: &str) -> Option<String> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        None
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        #[allow(clippy::disallowed_methods)]
        std::env::var(name).ok()
    }
}

/// Reads the OS-string environment variable `name`, or `None` if unset or in a browser.
pub fn var_os(name: &str) -> Option<std::ffi::OsString> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        let _ = name;
        None
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        std::env::var_os(name)
    }
}

/// An environment override read once, on first use, and remembered for the life of the process.
/// Rune's `RUNE_*` policy overrides are set before launch, but a policy may be asked for on every
/// event-loop turn, and each read of the environment takes a lock, an allocation and a copy.
pub struct Fixed {
    name: &'static str,
    value: std::sync::OnceLock<Option<Box<str>>>,
}

impl Fixed {
    pub const fn new(name: &'static str) -> Self {
        Self { name, value: std::sync::OnceLock::new() }
    }

    /// The variable as it was on first use, or `None` if unset, non-UTF-8, or in a browser.
    pub fn get(&self) -> Option<&str> {
        self.value.get_or_init(|| var(self.name).map(String::into_boxed_str)).as_deref()
    }
}

/// Returns `true` when `name` is set to `"1"`, `"true"`, `"TRUE"`, or `"yes"`.
pub fn flag(name: &str) -> bool {
    matches!(var(name).as_deref(), Some("1" | "true" | "TRUE" | "yes"))
}
