//! Non-OS backends: a recording injector for tests and a null injector for
//! `--dry-run` / benchmarks.

use std::sync::{Arc, Mutex};

use inputlink_core::{InputEvent, KeyCode, MouseButton};

use crate::InputInjector;

/// Discards everything (counts calls).
#[derive(Debug, Default)]
pub struct NullInjector {
    /// Calls received.
    pub calls: u64,
    /// Reported screen size.
    pub screen: (u16, u16),
}

impl InputInjector for NullInjector {
    fn motion(&mut self, _dx: i32, _dy: i32) {
        self.calls += 1;
    }
    fn abs(&mut self, _x: u16, _y: u16) {
        self.calls += 1;
    }
    fn wheel(&mut self, _v: i32, _h: i32) {
        self.calls += 1;
    }
    fn key(&mut self, _code: KeyCode, _down: bool) {
        self.calls += 1;
    }
    fn button(&mut self, _b: MouseButton, _down: bool) {
        self.calls += 1;
    }
    fn screen_size(&self) -> (u16, u16) {
        if self.screen == (0, 0) {
            (1920, 1080)
        } else {
            self.screen
        }
    }
    fn errors(&self) -> u64 {
        0
    }
}

/// Injected event, as recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Injected {
    /// Input event.
    Event(InputEvent),
    /// Absolute position.
    Abs(u16, u16),
}

/// Records every call (tests only: takes a lock per event).
#[derive(Clone, Debug, Default)]
pub struct RecordingInjector(pub Arc<Mutex<Vec<Injected>>>);

impl RecordingInjector {
    fn push(&self, i: Injected) {
        if let Ok(mut v) = self.0.lock() {
            v.push(i);
        }
    }
    /// Snapshot of what was injected.
    pub fn take(&self) -> Vec<Injected> {
        self.0
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default()
    }
}

impl InputInjector for RecordingInjector {
    fn motion(&mut self, dx: i32, dy: i32) {
        self.push(Injected::Event(InputEvent::MouseMove { dx, dy }));
    }
    fn abs(&mut self, x: u16, y: u16) {
        self.push(Injected::Abs(x, y));
    }
    fn wheel(&mut self, v: i32, h: i32) {
        self.push(Injected::Event(InputEvent::Wheel { v, h }));
    }
    fn key(&mut self, code: KeyCode, down: bool) {
        self.push(Injected::Event(InputEvent::Key { code, down }));
    }
    fn button(&mut self, button: MouseButton, down: bool) {
        self.push(Injected::Event(InputEvent::Button { button, down }));
    }
    fn screen_size(&self) -> (u16, u16) {
        (1920, 1080)
    }
    fn errors(&self) -> u64 {
        0
    }
}
