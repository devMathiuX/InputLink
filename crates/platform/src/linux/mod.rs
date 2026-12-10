//! Linux backends: evdev capture (with `EVIOCGRAB`) and uinput injection.
//!
//! Both work on X11 and Wayland: they live below the compositor, in the
//! kernel input layer.
//!
//! Permissions: the user must be able to read `/dev/input/event*` (client)
//! and write `/dev/uinput` (host). See `README.md` → "Permisos en Linux".

mod capture;
mod inject;
mod pads;

pub use capture::EvdevCapture;
pub use inject::UinputInjector;
pub use pads::{EvdevPads, UinputPads};

/// Name prefix of our virtual devices (the capture side skips them).
pub const VIRTUAL_PREFIX: &str = "InputLink";

pub(crate) const PERM_HINT_INPUT: &str = "en la app tocá \"Arreglar permisos\", o corré `inputlink permisos` (pide la contraseña una vez)";
pub(crate) const PERM_HINT_UINPUT: &str = "en la app tocá \"Arreglar permisos\", o corré `inputlink permisos` (pide la contraseña una vez)";
