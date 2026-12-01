//! CEF on macOS wants NSApp to speak Chromium's app protocols: it asks
//! `isHandlingSendEvent` to tell nested event loops apart. GPUI made the
//! application class, so the methods are added to it at runtime, before CEF
//! starts.

use std::{cell::Cell, ffi::c_char};

use objc2::{
    ffi,
    runtime::{AnyClass, AnyObject, AnyProtocol, Bool, Imp, Sel},
    sel,
};
use objc2_app_kit::NSApp;

thread_local! {
    static HANDLING: Cell<bool> = const { Cell::new(false) };
    static SEND_EVENT: Cell<Option<Imp>> = const { Cell::new(None) };
}

extern "C-unwind" fn is_handling_send_event(_this: &AnyObject, _sel: Sel) -> Bool {
    Bool::new(HANDLING.get())
}

extern "C-unwind" fn set_handling_send_event(_this: &AnyObject, _sel: Sel, handling: Bool) {
    HANDLING.set(handling.as_bool());
}

extern "C-unwind" fn send_event(this: &AnyObject, sel: Sel, event: *mut AnyObject) {
    let Some(original) = SEND_EVENT.get() else { return };
    let was = HANDLING.replace(true);
    // SAFETY: `original` is NSApplication's `sendEvent:`, with this signature.
    let original: extern "C-unwind" fn(&AnyObject, Sel, *mut AnyObject) = unsafe { std::mem::transmute(original) };
    original(this, sel, event);
    HANDLING.set(was);
}

/// Adds the protocol methods to NSApp's class. Main thread, once.
pub fn install() {
    let Some(mtm) = objc2::MainThreadMarker::new() else { return };
    let app = NSApp(mtm);
    // SAFETY: plain Objective-C runtime calls on a live class, from the main
    // thread before CEF (the only caller of these methods) starts.
    unsafe {
        let class = ffi::object_getClass((&*app as *const objc2_app_kit::NSApplication).cast()) as *mut AnyClass;
        let add = |sel: Sel, imp: Imp, types: &[u8]| {
            ffi::class_addMethod(class, sel, imp, types.as_ptr().cast::<c_char>());
        };
        add(sel!(isHandlingSendEvent), std::mem::transmute::<_, Imp>(is_handling_send_event as extern "C-unwind" fn(_, _) -> _), b"B@:\0");
        add(sel!(setHandlingSendEvent:), std::mem::transmute::<_, Imp>(set_handling_send_event as extern "C-unwind" fn(_, _, _)), b"v@:B\0");
        let method = ffi::class_getInstanceMethod(class, sel!(sendEvent:));
        if let Some(original) = ffi::method_getImplementation(method) {
            SEND_EVENT.set(Some(original));
            let ours = std::mem::transmute::<_, Imp>(send_event as extern "C-unwind" fn(_, _, _));
            // Inherited: add an override; defined by the class itself: replace it.
            if !ffi::class_addMethod(class, sel!(sendEvent:), ours, b"v@:@\0".as_ptr().cast()).as_bool() {
                ffi::method_setImplementation(method, ours);
            }
        }
        for name in ["CrAppProtocol", "CrAppControlProtocol", "CefAppProtocol"] {
            if let Some(protocol) = AnyProtocol::get(&std::ffi::CString::new(name).unwrap()) {
                ffi::class_addProtocol(class, protocol);
            }
        }
    }
}
