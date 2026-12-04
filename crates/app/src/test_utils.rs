//! Test support, behind the `test-utils` feature: the app template's component and its names.

/// The app template's component, as the flake built it.
pub const COMPONENT: &str = env!("LOCKET_TEMPLATE_COMPONENT");

/// The template's app, whose name its package's namespace is.
pub const APP: &str = "app-template";

/// The topic the template is handed: its own `notes`.
pub const NOTES: &str = "app-template/notes";

/// The topic the template appends each note to, shouted.
pub const SHOUTED: &str = "app-template/shouted";
