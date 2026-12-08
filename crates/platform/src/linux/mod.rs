//! Linux backends: evdev capture (with `EVIOCGRAB`) and uinput injection.
//!
//! Both work on X11 and Wayland: they live below the compositor, in the
//! kernel input layer.
//!
//! Permissions: the user must be able to read `/dev/input/event*` (client)
//! and write `/dev/uinput` (host). See `README.md` → "Permisos en Linux".

mod capture;
mod inject;

pub use capture::EvdevCapture;
pub use inject::UinputInjector;

/// Name prefix of our virtual devices (the capture side skips them).
pub const VIRTUAL_PREFIX: &str = "InputLink";

pub(crate) const PERM_HINT_INPUT: &str = "agregá tu usuario al grupo `input` (sudo usermod -aG input $USER, y volvé a iniciar sesión) o instalá la regla udev de packaging/linux/70-inputlink.rules";
pub(crate) const PERM_HINT_UINPUT: &str = "cargá el módulo (sudo modprobe uinput) e instalá la regla udev de packaging/linux/70-inputlink.rules para dar acceso de escritura a /dev/uinput";
