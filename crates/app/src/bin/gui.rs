//! `inputlink-gui`: the double-click app (no console window on Windows).

#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    if let Err(e) = inputlink::gui_main() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
