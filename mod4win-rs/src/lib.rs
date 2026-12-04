#![allow(
    clippy::too_many_arguments,
    clippy::needless_range_loop,
    clippy::field_reassign_with_default
)]

/// Canonical SemVer string from `Cargo.toml` (e.g. `"3.2.0"`).
pub const APP_SEMVER: &str = env!("CARGO_PKG_VERSION");

/// Classic 4-character MOD4WIN display version derived from `Cargo.toml` (`"3.20"`, `"3.12"`).
pub const APP_DISPLAY_VER: &str = env!("MOD4WIN_DISPLAY_VER");

/// Main application title (`"MOD4WIN 3.20"`).
pub const APP_TITLE: &str = env!("MOD4WIN_APP_TITLE");

/// Default window & dialog title constants derived from `Cargo.toml`.
pub const APP_SETUP_TITLE: &str = concat!("MOD4WIN ", env!("MOD4WIN_DISPLAY_VER"), " Setup");
pub const APP_INFO_TITLE: &str = concat!("MOD4WIN ", env!("MOD4WIN_DISPLAY_VER"), " Module Info");
pub const APP_ABOUT_TITLE: &str = concat!("MOD4WIN ", env!("MOD4WIN_DISPLAY_VER"), " About");
pub const APP_ABOUT_MODERN_TITLE: &str = concat!("About MOD4WIN ", env!("MOD4WIN_DISPLAY_VER"));
pub const APP_ABOUT_MODERN_TITLE_DE: &str = concat!("Über MOD4WIN ", env!("MOD4WIN_DISPLAY_VER"));
pub const APP_OPEN_TITLE: &str = concat!("MOD4WIN ", env!("MOD4WIN_DISPLAY_VER"), " Open Files");

#[cfg(feature = "diff-suite")]
pub mod diff_suite;
pub mod engine;
pub mod single_instance;
pub mod ui;
#[cfg(feature = "retro-win32")]
pub mod win32s_shim;
