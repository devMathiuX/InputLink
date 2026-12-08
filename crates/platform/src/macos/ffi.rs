//! Minimal FFI for frameworks not covered by `core-graphics`.

#![allow(non_upper_case_globals, non_snake_case)]

use core::ffi::c_void;

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::{CFString, CFStringRef};

pub type IOHIDManagerRef = *mut c_void;
pub type IOHIDValueRef = *mut c_void;
pub type IOHIDElementRef = *mut c_void;
pub type IOReturn = i32;
pub type IOHIDValueCallback = unsafe extern "C" fn(
    ctx: *mut c_void,
    result: IOReturn,
    sender: *mut c_void,
    value: IOHIDValueRef,
);

pub const QOS_CLASS_USER_INTERACTIVE: u32 = 0x21;
pub const kIOHIDOptionsTypeNone: u32 = 0;
pub const kIOReturnSuccess: IOReturn = 0;

unsafe extern "C" {
    pub fn pthread_set_qos_class_self_np(qos: u32, relative_priority: i32) -> i32;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    pub fn IOHIDManagerCreate(allocator: *const c_void, options: u32) -> IOHIDManagerRef;
    pub fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: *const c_void);
    pub fn IOHIDManagerRegisterInputValueCallback(
        manager: IOHIDManagerRef,
        callback: IOHIDValueCallback,
        context: *mut c_void,
    );
    pub fn IOHIDManagerScheduleWithRunLoop(
        manager: IOHIDManagerRef,
        run_loop: *const c_void,
        mode: CFStringRef,
    );
    pub fn IOHIDManagerUnscheduleFromRunLoop(
        manager: IOHIDManagerRef,
        run_loop: *const c_void,
        mode: CFStringRef,
    );
    pub fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: u32) -> IOReturn;
    pub fn IOHIDManagerClose(manager: IOHIDManagerRef, options: u32) -> IOReturn;
    pub fn IOHIDValueGetElement(value: IOHIDValueRef) -> IOHIDElementRef;
    pub fn IOHIDValueGetIntegerValue(value: IOHIDValueRef) -> isize;
    pub fn IOHIDElementGetUsagePage(element: IOHIDElementRef) -> u32;
    pub fn IOHIDElementGetUsage(element: IOHIDElementRef) -> u32;
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    pub fn AXIsProcessTrusted() -> bool;
    pub fn AXIsProcessTrustedWithOptions(options: *const c_void) -> bool;
    pub static kAXTrustedCheckOptionPrompt: CFStringRef;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub fn CGPreflightListenEventAccess() -> bool;
    pub fn CGRequestListenEventAccess() -> bool;
    pub fn CGEventTapEnable(tap: *const c_void, enable: bool);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFRelease(cf: *const c_void);
}

/// `AXIsProcessTrustedWithOptions({kAXTrustedCheckOptionPrompt: true})`.
///
/// # Safety
/// Must be called on a thread where CoreFoundation is usable (any thread).
pub unsafe fn ax_trusted_with_prompt() -> bool {
    // SAFETY: the extern static is a valid CFString provided by the framework.
    let key = unsafe { CFString::wrap_under_get_rule(kAXTrustedCheckOptionPrompt) };
    let dict = CFDictionary::from_CFType_pairs(&[(key, CFBoolean::true_value())]);
    // SAFETY: `dict` is alive for the call.
    unsafe { AXIsProcessTrustedWithOptions(dict.as_concrete_TypeRef().cast()) }
}
