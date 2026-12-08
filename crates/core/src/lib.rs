//! # inputlink-core
//!
//! Shared, allocation-free building blocks for InputLink:
//!
//! * [`event`]: input event types ([`KeyCode`], [`MouseButton`], [`InputEvent`]…).
//! * [`keymap`]: HID ↔ evdev ↔ Windows scancode ↔ macOS keycode table.
//! * [`codec`]: compact binary wire format (see `docs/ARCHITECTURE.md` §4).
//! * [`pressed`]: pressed-key state machine (stuck-key prevention).
//! * [`scale`]: sensitivity scaling with sub-pixel residue.
//! * [`clock`]: monotonic microsecond clock shared by client and host.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
#![warn(missing_docs)]

pub mod clock;
pub mod codec;
pub mod event;
pub mod keymap;
pub mod pressed;
pub mod scale;

pub use event::{InputEvent, KeyCode, MouseButton, MouseMode, ReliableEvent};
pub use pressed::PressedState;
pub use scale::SubpixelScaler;
