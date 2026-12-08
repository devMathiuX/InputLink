//! Last-resort release of grab / cursor lock, callable from a panic hook or a
//! signal handler thread. Backends register a plain `fn()` once at startup.

use std::sync::Mutex;

static RELEASERS: Mutex<Vec<fn()>> = Mutex::new(Vec::new());

/// Register a release function (called at most a few times per process).
pub fn register(f: fn()) {
    if let Ok(mut v) = RELEASERS.lock() {
        if !v.contains(&f) {
            v.push(f);
        }
    }
}

/// Run every registered release function. Never panics; tolerates a
/// poisoned lock (we may be inside a panic).
pub fn release_all() {
    let fns: Vec<fn()> = match RELEASERS.lock() {
        Ok(v) => v.clone(),
        Err(p) => p.into_inner().clone(),
    };
    for f in fns {
        let _ = std::panic::catch_unwind(f);
    }
}
