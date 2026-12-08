//! Raw Input + low-level hooks capture. See module docs.

use std::cell::Cell;
use std::sync::Arc;

use inputlink_core::{InputEvent, MouseButton, PressedState, ReliableEvent, keymap};
use tracing::{info, warn};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW};
use windows::Win32::UI::Input::{
    GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER,
    RID_INPUT, RIDEV_INPUTSINK, RIDEV_REMOVE, RIM_TYPEMOUSE, RegisterRawInputDevices,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, ClipCursor, CreateCursor, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetCursorPos, GetMessageW, HHOOK, HWND_MESSAGE, KBDLLHOOKSTRUCT,
    LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, OCR_APPSTARTING,
    OCR_CROSS, OCR_HAND, OCR_IBEAM, OCR_NO, OCR_NORMAL, OCR_SIZEALL, OCR_SIZENESW, OCR_SIZENS,
    OCR_SIZENWSE, OCR_SIZEWE, OCR_UP, OCR_WAIT, RegisterClassExW, SPI_SETCURSORS,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetSystemCursor, SetTimer, SetWindowsHookExW,
    SystemParametersInfoW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_INPUT, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_TIMER, WM_XBUTTONDOWN, WM_XBUTTONUP, WNDCLASSEXW,
};
use windows::core::w;

use crate::{
    CaptureControl, CaptureHandler, ErrorKind, InputCapture, PlatformError, Result, Verdict,
};

const TIMER_ID: usize = 1;
const TIMER_MS: u32 = 50;

/// Per-run state reachable from the hook callbacks (which get no user data).
struct Ctx {
    handler: *mut (dyn CaptureHandler + 'static),
    ctl: Arc<CaptureControl>,
    keys: PressedState,
    applied_gen: u32,
    clipped: bool,
    hidden: bool,
}

thread_local! {
    /// Set only while `run` executes on this thread; hooks and the window
    /// procedure are invoked on this same thread from `GetMessageW`.
    static CTX: Cell<*mut Ctx> = const { Cell::new(std::ptr::null_mut()) };
}

/// Run `f` with the current context, if any.
fn with_ctx<R>(f: impl FnOnce(&mut Ctx) -> R) -> Option<R> {
    let p = CTX.with(Cell::get);
    if p.is_null() {
        return None;
    }
    // SAFETY: `p` points to the `Ctx` on `run`'s stack frame, valid until
    // `run` resets CTX to null before returning. All callers run on this
    // thread, and calls never nest (handlers do not pump messages), so there
    // is no aliasing `&mut`.
    Some(f(unsafe { &mut *p }))
}

impl Ctx {
    fn emit(&mut self, ev: InputEvent) -> Verdict {
        // SAFETY: `handler` outlives `run` (borrowed for its whole duration).
        let v = unsafe { (*self.handler).on_event(ev) };
        self.apply_state();
        v
    }

    fn apply_state(&mut self) {
        let g = self.ctl.generation();
        if g == self.applied_gen {
            return;
        }
        self.applied_gen = g;
        let grab = self.ctl.grab();
        if grab {
            clip_here();
            self.clipped = true;
        } else if self.clipped {
            unclip();
            self.clipped = false;
        }
        let hide = grab && self.ctl.lock_cursor();
        if hide && !self.hidden {
            hide_cursor();
            self.hidden = true;
        } else if !hide && self.hidden {
            restore_cursor();
            self.hidden = false;
        }
    }
}

fn clip_here() {
    let mut p = POINT::default();
    // SAFETY: out-pointer to a local.
    if unsafe { GetCursorPos(&mut p) }.is_ok() {
        let r = RECT {
            left: p.x,
            top: p.y,
            right: p.x + 1,
            bottom: p.y + 1,
        };
        // SAFETY: pointer to a local RECT.
        let _ = unsafe { ClipCursor(Some(&r)) };
    }
}

fn unclip() {
    // SAFETY: None removes the clip.
    let _ = unsafe { ClipCursor(None) };
}

const CURSORS: [windows::Win32::UI::WindowsAndMessaging::SYSTEM_CURSOR_ID; 13] = [
    OCR_NORMAL,
    OCR_IBEAM,
    OCR_HAND,
    OCR_WAIT,
    OCR_APPSTARTING,
    OCR_CROSS,
    OCR_NO,
    OCR_SIZEALL,
    OCR_SIZENESW,
    OCR_SIZENS,
    OCR_SIZENWSE,
    OCR_SIZEWE,
    OCR_UP,
];

fn hide_cursor() {
    let and = [0xFFu8; 128];
    let xor = [0u8; 128];
    for id in CURSORS {
        // SAFETY: 32×32 monochrome masks (128 bytes each) on the stack.
        // SetSystemCursor takes ownership of the created cursor.
        unsafe {
            if let Ok(c) = CreateCursor(
                None,
                0,
                0,
                32,
                32,
                and.as_ptr().cast(),
                xor.as_ptr().cast(),
            ) {
                let _ = SetSystemCursor(c, id);
            }
        }
    }
}

/// Reload the user's cursor scheme.
pub(crate) fn restore_cursor() {
    // SAFETY: documented way to restore system cursors; no pointers.
    let _ = unsafe {
        SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0))
    };
}

/// Emergency release (panic hook / signals): any thread.
fn emergency() {
    unclip();
    restore_cursor();
}

unsafe extern "system" fn keyboard_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_KEYBOARD_LL with code >= 0, lParam points to a
        // KBDLLHOOKSTRUCT valid for the duration of the call.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if !k.flags.contains(LLKHF_INJECTED) {
            let block = with_ctx(|ctx| on_key(ctx, k)).unwrap_or(false);
            if block {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: forwarding the unmodified hook arguments.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn on_key(ctx: &mut Ctx, k: &KBDLLHOOKSTRUCT) -> bool {
    let down = !k.flags.contains(LLKHF_UP);
    let ext = k.flags.contains(LLKHF_EXTENDED);
    let mut sc = k.scanCode as u16;
    let mut ext2 = ext;
    if sc == 0 {
        // Some keys (media, some laptops) report no scancode.
        // SAFETY: pure lookup.
        let v = unsafe { MapVirtualKeyW(k.vkCode, MAPVK_VK_TO_VSC_EX) } as u16;
        sc = v & 0xFF;
        ext2 = v & 0xFF00 == 0xE000;
    }
    let Some(code) = keymap::from_win_scancode(sc, ext2) else {
        return ctx.ctl.grab();
    };
    // LL hooks deliver autorepeat as more key-downs: drop them.
    let ev = if down {
        ReliableEvent::KeyDown(code)
    } else {
        ReliableEvent::KeyUp(code)
    };
    if down && ctx.keys.is_key_down(code) {
        return ctx.ctl.grab();
    }
    ctx.keys.apply(ev);
    let v = ctx.emit(InputEvent::Key { code, down });
    v == Verdict::Block || ctx.ctl.grab()
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_MOUSE_LL with code >= 0, lParam points to a
        // MSLLHOOKSTRUCT valid for the duration of the call.
        let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if m.flags & LLMHF_INJECTED == 0 {
            let block = with_ctx(|ctx| on_mouse(ctx, wp.0 as u32, m)).unwrap_or(false);
            if block {
                return LRESULT(1);
            }
        }
    }
    // SAFETY: forwarding the unmodified hook arguments.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn on_mouse(ctx: &mut Ctx, msg: u32, m: &MSLLHOOKSTRUCT) -> bool {
    let hi = (m.mouseData >> 16) as u16;
    let ev = match msg {
        WM_MOUSEMOVE => return false, // motion comes from Raw Input; clip handles it
        WM_LBUTTONDOWN | WM_LBUTTONUP => InputEvent::Button {
            button: MouseButton::Left,
            down: msg == WM_LBUTTONDOWN,
        },
        WM_RBUTTONDOWN | WM_RBUTTONUP => InputEvent::Button {
            button: MouseButton::Right,
            down: msg == WM_RBUTTONDOWN,
        },
        WM_MBUTTONDOWN | WM_MBUTTONUP => InputEvent::Button {
            button: MouseButton::Middle,
            down: msg == WM_MBUTTONDOWN,
        },
        WM_XBUTTONDOWN | WM_XBUTTONUP => InputEvent::Button {
            button: if hi == 1 {
                MouseButton::Back
            } else {
                MouseButton::Forward
            },
            down: msg == WM_XBUTTONDOWN,
        },
        WM_MOUSEWHEEL => InputEvent::Wheel {
            v: i32::from(hi as i16),
            h: 0,
        },
        WM_MOUSEHWHEEL => InputEvent::Wheel {
            v: 0,
            h: i32::from(hi as i16),
        },
        _ => return ctx.ctl.grab(),
    };
    let v = ctx.emit(ev);
    v == Verdict::Block || ctx.ctl.grab()
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_INPUT => {
            let mut raw = RAWINPUT::default();
            let mut size = std::mem::size_of::<RAWINPUT>() as u32;
            // SAFETY: lParam is the HRAWINPUT of this WM_INPUT; `raw` is a
            // properly aligned buffer of `size` bytes.
            let n = unsafe {
                GetRawInputData(
                    HRAWINPUT(lp.0 as _),
                    RID_INPUT,
                    Some((&mut raw as *mut RAWINPUT).cast()),
                    &mut size,
                    std::mem::size_of::<RAWINPUTHEADER>() as u32,
                )
            };
            if n != u32::MAX && n > 0 && raw.header.dwType == RIM_TYPEMOUSE.0 {
                // SAFETY: dwType says the union holds a RAWMOUSE.
                let mouse = unsafe { raw.data.mouse };
                if mouse.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0
                    && (mouse.lLastX != 0 || mouse.lLastY != 0)
                {
                    with_ctx(|ctx| {
                        ctx.emit(InputEvent::MouseMove {
                            dx: mouse.lLastX,
                            dy: mouse.lLastY,
                        })
                    });
                }
            }
            // SAFETY: default processing frees the raw input buffer.
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
        WM_TIMER => {
            with_ctx(|ctx| {
                // SAFETY: handler valid during run.
                unsafe { (*ctx.handler).on_idle() };
                // Windows drops the clip on focus changes/UAC: re-assert it.
                if ctx.clipped {
                    clip_here();
                }
                ctx.apply_state();
            });
            LRESULT(0)
        }
        // SAFETY: default processing for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// Windows capture backend.
pub struct WinCapture {
    ctl: Arc<CaptureControl>,
}

impl WinCapture {
    /// Create (hooks are installed in `run`, on the capture thread).
    pub fn new(ctl: Arc<CaptureControl>) -> Result<Self> {
        super::dpi_aware();
        crate::emergency::register(emergency);
        Ok(Self { ctl })
    }
}

fn os_err(what: &str, e: windows::core::Error) -> PlatformError {
    PlatformError::new(
        ErrorKind::Os,
        format!("{what}: {e}"),
        "si un antivirus bloquea los hooks de teclado, agregá una excepción para inputlink.exe",
    )
}

struct Hooks {
    kb: HHOOK,
    ms: HHOOK,
    hwnd: HWND,
}

impl Drop for Hooks {
    fn drop(&mut self) {
        // SAFETY: handles created in `install` on this thread.
        unsafe {
            let _ = UnhookWindowsHookEx(self.kb);
            let _ = UnhookWindowsHookEx(self.ms);
            let rid = RAWINPUTDEVICE {
                usUsagePage: 0x01,
                usUsage: 0x02,
                dwFlags: RIDEV_REMOVE,
                hwndTarget: HWND::default(),
            };
            let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
            let _ = DestroyWindow(self.hwnd);
        }
        unclip();
    }
}

fn install() -> Result<Hooks> {
    // SAFETY: standard window-class / message-only window creation with
    // static strings; all pointers reference live locals or statics.
    unsafe {
        let hmod = GetModuleHandleW(None).map_err(|e| os_err("GetModuleHandleW", e))?;
        let hinst = HINSTANCE(hmod.0);
        let class = w!("InputLinkCapture");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinst,
            lpszClassName: class,
            ..Default::default()
        };
        RegisterClassExW(&wc); // 0 if already registered: fine.
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!("InputLink"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinst),
            None,
        )
        .map_err(|e| os_err("CreateWindowExW", e))?;
        let rid = RAWINPUTDEVICE {
            usUsagePage: 0x01, // Generic Desktop
            usUsage: 0x02,     // Mouse
            dwFlags: RIDEV_INPUTSINK,
            hwndTarget: hwnd,
        };
        RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32)
            .map_err(|e| os_err("RegisterRawInputDevices", e))?;
        let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), Some(hinst), 0)
            .map_err(|e| os_err("SetWindowsHookExW(WH_KEYBOARD_LL)", e))?;
        let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), Some(hinst), 0)
            .map_err(|e| os_err("SetWindowsHookExW(WH_MOUSE_LL)", e))?;
        SetTimer(Some(hwnd), TIMER_ID, TIMER_MS, None);
        Ok(Hooks { kb, ms, hwnd })
    }
}

impl InputCapture for WinCapture {
    fn run(&mut self, handler: &mut dyn CaptureHandler) -> Result<()> {
        // SAFETY: erase the borrow's lifetime to store it in the thread-local
        // context; CTX is reset to null before this function returns, so the
        // pointer is never used after `handler`'s borrow ends.
        let handler: *mut (dyn CaptureHandler + 'static) =
            unsafe { std::mem::transmute(handler as *mut dyn CaptureHandler) };
        let mut ctx = Ctx {
            handler,
            ctl: Arc::clone(&self.ctl),
            keys: PressedState::new(),
            applied_gen: u32::MAX,
            clipped: false,
            hidden: false,
        };
        CTX.with(|c| c.set(&mut ctx));
        let hooks = match install() {
            Ok(h) => h,
            Err(e) => {
                CTX.with(|c| c.set(std::ptr::null_mut()));
                return Err(e);
            }
        };
        info!("captura Windows activa (Raw Input + hooks LL)");
        let mut msg = MSG::default();
        while !self.ctl.stopped() {
            // SAFETY: standard message loop on the thread that owns the hooks.
            let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
            if r.0 <= 0 {
                if r.0 < 0 {
                    warn!("GetMessageW falló");
                }
                break;
            }
            // SAFETY: msg was filled by GetMessageW.
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        drop(hooks);
        if ctx.hidden {
            restore_cursor();
        }
        CTX.with(|c| c.set(std::ptr::null_mut()));
        Ok(())
    }
}

impl Drop for WinCapture {
    fn drop(&mut self) {
        emergency();
    }
}
