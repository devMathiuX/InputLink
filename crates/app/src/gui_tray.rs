//! Windows notification-area (tray) icon. Closing the window hides it here
//! instead of quitting, so a running host/client keeps working in the
//! background; "Salir" in the icon's menu really quits.
//!
//! While the window is hidden eframe does not run `App::ui` (Windows sends no
//! redraws to a hidden window), so the icon's handlers show the window with
//! Win32 directly; the next frame then syncs winit with
//! `ViewportCommand::Visible(true)`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui::{self, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    IsIconic, SW_RESTORE, SW_SHOW, SetForegroundWindow, ShowWindow,
};

pub(crate) struct Tray {
    _icon: TrayIcon,
    /// Set by the handlers when they showed the window behind winit's back.
    shown: Arc<AtomicBool>,
    /// "Salir" was picked: let the next close go through.
    quit: Arc<AtomicBool>,
    hidden: bool,
}

impl Tray {
    /// Create the icon. `None` (logged) if Windows refuses it: the window
    /// then closes normally.
    pub(crate) fn new(cc: &eframe::CreationContext<'_>, icon: &egui::IconData) -> Option<Self> {
        let hwnd = match cc.window_handle().map(|h| h.as_raw()) {
            Ok(RawWindowHandle::Win32(h)) => h.hwnd.get(),
            _ => {
                tracing::warn!("bandeja: no se obtuvo la ventana; cerrar saldrá de la app");
                return None;
            }
        };
        let open = MenuItem::new("Abrir InputLink", true, None);
        let exit = MenuItem::new("Salir", true, None);
        let menu = Menu::new();
        let built = menu
            .append_items(&[&open, &PredefinedMenuItem::separator(), &exit])
            .map_err(|e| e.to_string())
            .and_then(|()| {
                tray_icon::Icon::from_rgba(icon.rgba.clone(), icon.width, icon.height)
                    .map_err(|e| e.to_string())
            })
            .and_then(|img| {
                TrayIconBuilder::new()
                    .with_tooltip("InputLink")
                    .with_icon(img)
                    .with_menu(Box::new(menu))
                    .with_menu_on_left_click(false)
                    .build()
                    .map_err(|e| e.to_string())
            });
        let tray_icon = match built {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!("bandeja: no se pudo crear el icono ({e}); cerrar saldrá de la app");
                return None;
            }
        };

        let shown = Arc::new(AtomicBool::new(false));
        let quit = Arc::new(AtomicBool::new(false));
        let show = {
            let ctx = cc.egui_ctx.clone();
            let shown = Arc::clone(&shown);
            move || {
                show_window(hwnd);
                shown.store(true, Ordering::Release);
                ctx.request_repaint();
            }
        };

        let on_click = show.clone();
        TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                on_click();
            }
        }));
        let (open_id, exit_id) = (open.id().clone(), exit.id().clone());
        let quit_flag = Arc::clone(&quit);
        MenuEvent::set_event_handler(Some(Arc::new(move |ev: MenuEvent| {
            if ev.id == exit_id {
                // Show it so eframe runs a frame and closes cleanly (services
                // are dropped and release held keys).
                quit_flag.store(true, Ordering::Release);
                show();
            } else if ev.id == open_id {
                show();
            }
        })));

        Some(Self {
            _icon: tray_icon,
            shown,
            quit,
            hidden: false,
        })
    }

    /// Call once per frame, before anything else reads `close_requested`.
    pub(crate) fn update(&mut self, ctx: &egui::Context) {
        if self.quit.load(Ordering::Acquire) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }
        if self.shown.swap(false, Ordering::AcqRel) {
            self.hidden = false;
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(ViewportCommand::Focus);
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            if !self.hidden {
                tracing::info!(
                    "ventana oculta: InputLink sigue en la bandeja (icono junto al reloj; \
                     clic para abrir, \"Salir\" en su menú para cerrar)"
                );
            }
            self.hidden = true;
        }
    }
}

fn show_window(hwnd: isize) {
    let hwnd = HWND(hwnd as *mut core::ffi::c_void);
    // SAFETY: plain Win32 calls on our own top-level window handle, made on
    // the main thread (tray-icon runs its handlers from the window procedure
    // of its hidden window, which winit's message loop pumps). A stale handle
    // only makes the calls fail.
    unsafe {
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );
        let _ = SetForegroundWindow(hwnd);
    }
}
