//! Safe SANE wrapper: device enumeration, option model, and the per-device
//! worker thread that owns every handle.
//!
//! Hard constraint (the reason for the worker thread): SANE backends are not
//! thread-safe and expect all calls on one handle — including `sane_cancel`
//! and `sane_close` — to come from the thread that opened it. AirSane's C++
//! original violates this on the purge path, which is the suspected cause of
//! the disconnect crashes this rewrite is meant to eliminate.

/// True when a SANE backend (real or stub) could be loaded.
pub fn backend_available() -> bool {
    airsane_sys::ops().is_some()
}

/// Human-readable reason why no backend is available, if any.
pub fn backend_error() -> Option<&'static str> {
    if backend_available() {
        None
    } else {
        Some("libsane not found (tried libsane.so.1, libsane.so); build with --features stub to use the fake backend")
    }
}
