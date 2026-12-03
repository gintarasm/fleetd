//! `fleet-gui --snapshot <png>` (ADR 0193): once the agents are listed
//! (and the `--open` ones shown), let the window settle, write one PNG of
//! the app's own window and exit 0.
//!
//! The shot is the window server's image of our own window
//! (`CGWindowListCreateImage` on our window number). A process may read
//! its own windows without the Screen Recording permission, so no TCC
//! prompt shows, however often the binary is rebuilt (an ad-hoc signed
//! build gets a new cdhash, and with it a new TCC identity, each time).
//! Other apps' windows and the desktop are not ours: where the window is
//! see-through (blur, glass) the PNG keeps the alpha.
//!
//! Like bench mode, the window floats above other apps' windows on every
//! Space (an occluded window presents no frames), the connect sheet never
//! shows (a failed connect exits [`EXIT_NO_FLEETD`]), and a shot not taken
//! within [`WATCHDOG`], or with the screen locked or the display asleep
//! (the shot would be blank), exits [`EXIT_TIMEOUT`]. A failed capture or write
//! exits [`EXIT_CAPTURE`]. Nothing of this launch (panes, the overrides)
//! is saved: `AppState::save_now` writes nothing in snapshot mode, and the
//! app exits without its quit handler.

use std::ffi::{c_char, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{App, AsyncApp, Window};

use super::app_state::AppState;
use crate::core::snapshot::Snapshot;

pub const EXIT_NO_FLEETD: i32 = 3;
pub const EXIT_TIMEOUT: i32 = 4;
pub const EXIT_CAPTURE: i32 = 5;
/// A shot not taken this long (plus the settle time) after launch gives up.
pub const WATCHDOG: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);

static SPEC: OnceLock<Snapshot> = OnceLock::new();
static LISTED: AtomicBool = AtomicBool::new(false);

/// Snapshot mode for this launch; arms the watchdog. Call once at launch.
pub fn init(spec: Snapshot) {
    let limit = WATCHDOG + spec.settle;
    let _ = SPEC.set(spec);
    std::thread::spawn(move || {
        std::thread::sleep(limit);
        eprintln!(
            "fleet-gui: snapshot not taken within {limit:?} (no frame presented? a locked screen or a sleeping display draws none)"
        );
        std::process::exit(EXIT_TIMEOUT);
    });
}

pub fn active() -> bool {
    SPEC.get().is_some()
}

/// A startup connect failed in snapshot mode.
pub fn connect_failed(reason: Option<&str>) -> ! {
    eprintln!(
        "fleet-gui: snapshot: cannot connect to fleetd: {}",
        reason.unwrap_or("no saved connection, no local fleetd")
    );
    std::process::exit(EXIT_NO_FLEETD);
}

/// The workspace window opened: in snapshot mode it floats above other
/// apps' windows (see `bench::window_opened`).
pub fn window_opened(window: &Window) {
    if active() {
        super::bench::raise(window);
    }
}

/// The session's agent list arrived.
pub fn agents_listed() {
    LISTED.store(true, Ordering::Relaxed);
}

/// The app connected to its fleetd: the shot follows once the agents are
/// listed and shown and the window has settled.
pub fn connected(cx: &mut App) {
    let Some(spec) = SPEC.get() else {
        return;
    };
    cx.spawn(async move |cx: &mut AsyncApp| {
        let handle = loop {
            let window = cx
                .update(|cx| AppState::global(cx).and_then(|a| a.read(cx).window))
                .ok()
                .flatten();
            if let Some(h) = window {
                break h;
            }
            cx.background_executor().timer(POLL).await;
        };
        while !LISTED.load(Ordering::Relaxed) {
            cx.background_executor().timer(POLL).await;
        }
        if let Some((first, rest)) = spec.open.split_first() {
            let _ = handle.update(cx, |ws, window, cx| {
                ws.bench_open(*first, rest, window, cx);
            });
        }
        cx.background_executor().timer(spec.settle).await;
        let _ = handle.update(cx, |_, window, _| {
            // SAFETY: plain CoreGraphics / CoreFoundation queries.
            if let Some(why) = unsafe { ffi::screen_unavailable() } {
                eprintln!("fleet-gui: snapshot: {why}: the window draws nothing to capture");
                std::process::exit(EXIT_TIMEOUT);
            }
            match capture(window, &spec.path) {
                Ok((w, h)) => {
                    println!("{} {w}x{h}", spec.path.display());
                    std::process::exit(0);
                }
                Err(e) => {
                    eprintln!("fleet-gui: snapshot: {e}");
                    std::process::exit(EXIT_CAPTURE);
                }
            }
        });
    })
    .detach();
}

/// Writes `window`'s current image to `path` as a PNG, at the display's
/// scale, without the window shadow; returns its size in pixels.
fn capture(window: &Window, path: &Path) -> Result<(usize, usize), String> {
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = HasWindowHandle::window_handle(window).map_err(|e| e.to_string())?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else {
        return Err("not an AppKit window".into());
    };
    // SAFETY: gpui's AppKit handle points at the window's live content
    // view, and this runs on the main thread (gpui's foreground).
    let view: &NSView = unsafe { h.ns_view.cast::<NSView>().as_ref() };
    let ns_window = view.window().ok_or("the view has no window")?;
    let number = u32::try_from(ns_window.windowNumber()).map_err(|_| "no window number")?;
    // SAFETY: plain CoreGraphics / ImageIO / CoreFoundation calls; every
    // object created here is released here.
    unsafe { ffi::write_window_png(number, path) }
}

mod ffi {
    use super::*;

    #[repr(C)]
    struct CGPoint {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    struct CGSize {
        width: f64,
        height: f64,
    }
    #[repr(C)]
    struct CGRect {
        origin: CGPoint,
        size: CGSize,
    }

    /// `kCGWindowListOptionIncludingWindow`.
    const INCLUDING_WINDOW: u32 = 1 << 3;
    /// `kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution`.
    const IMAGE_OPTIONS: u32 = (1 << 0) | (1 << 3);
    /// `kCFStringEncodingUTF8`.
    const UTF8: u32 = 0x0800_0100;

    type CreateImage = unsafe extern "C" fn(CGRect, u32, u32, u32) -> *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
        fn CFDictionaryGetValue(dict: *const c_void, key: *const c_void) -> *const c_void;
        fn CFBooleanGetValue(b: *const c_void) -> bool;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            s: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFURLCreateFromFileSystemRepresentation(
            alloc: *const c_void,
            buffer: *const u8,
            len: isize,
            is_dir: bool,
        ) -> *const c_void;
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGImageGetWidth(image: *const c_void) -> usize;
        fn CGImageGetHeight(image: *const c_void) -> usize;
        fn CGMainDisplayID() -> u32;
        fn CGDisplayIsAsleep(display: u32) -> u32;
        fn CGSessionCopyCurrentDictionary() -> *const c_void;
    }

    #[link(name = "ImageIO", kind = "framework")]
    unsafe extern "C" {
        fn CGImageDestinationCreateWithURL(
            url: *const c_void,
            ty: *const c_void,
            count: usize,
            options: *const c_void,
        ) -> *const c_void;
        fn CGImageDestinationAddImage(
            dest: *const c_void,
            image: *const c_void,
            props: *const c_void,
        );
        fn CGImageDestinationFinalize(dest: *const c_void) -> bool;
    }

    /// `CGWindowListCreateImage`, looked up at run time: the macOS 15 SDK
    /// marks it unavailable in favour of ScreenCaptureKit, which lists
    /// windows only with the Screen Recording permission; the system still
    /// has it.
    unsafe fn create_image() -> Option<CreateImage> {
        let lib = c"/System/Library/Frameworks/CoreGraphics.framework/CoreGraphics";
        // SAFETY: CoreGraphics is already loaded; dlopen only adds a reference.
        let handle = unsafe { libc::dlopen(lib.as_ptr(), libc::RTLD_NOW) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: the symbol, when present, has this C signature.
        let sym = unsafe { libc::dlsym(handle, c"CGWindowListCreateImage".as_ptr()) };
        (!sym.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, CreateImage>(sym) })
    }

    /// Why nothing on screen draws now (a locked screen, a sleeping
    /// display): the capture would be blank.
    pub(super) unsafe fn screen_unavailable() -> Option<&'static str> {
        if unsafe { CGDisplayIsAsleep(CGMainDisplayID()) } != 0 {
            return Some("the display is asleep");
        }
        let session = unsafe { CGSessionCopyCurrentDictionary() };
        if session.is_null() {
            return None;
        }
        let key = unsafe {
            CFStringCreateWithCString(std::ptr::null(), c"CGSSessionScreenIsLocked".as_ptr(), UTF8)
        };
        // Present (and true) only while locked; owned by the dictionary.
        let value = if key.is_null() {
            std::ptr::null()
        } else {
            unsafe { CFDictionaryGetValue(session, key) }
        };
        let locked = !value.is_null() && unsafe { CFBooleanGetValue(value) };
        for cf in [key, session] {
            if !cf.is_null() {
                unsafe { CFRelease(cf) };
            }
        }
        locked.then_some("the screen is locked")
    }

    pub(super) unsafe fn write_window_png(
        window: u32,
        path: &Path,
    ) -> Result<(usize, usize), String> {
        let create = unsafe { create_image() }.ok_or("CGWindowListCreateImage is missing")?;
        let null = CGRect {
            origin: CGPoint {
                x: f64::INFINITY,
                y: f64::INFINITY,
            },
            size: CGSize {
                width: 0.0,
                height: 0.0,
            },
        };
        let image = unsafe { create(null, INCLUDING_WINDOW, window, IMAGE_OPTIONS) };
        if image.is_null() {
            return Err(format!("no image of window {window}"));
        }
        let size = unsafe { (CGImageGetWidth(image), CGImageGetHeight(image)) };
        let bytes = path.as_os_str().as_bytes();
        let url = unsafe {
            CFURLCreateFromFileSystemRepresentation(
                std::ptr::null(),
                bytes.as_ptr(),
                bytes.len() as isize,
                false,
            )
        };
        let ty =
            unsafe { CFStringCreateWithCString(std::ptr::null(), c"public.png".as_ptr(), UTF8) };
        let dest = if url.is_null() || ty.is_null() {
            std::ptr::null()
        } else {
            unsafe { CGImageDestinationCreateWithURL(url, ty, 1, std::ptr::null()) }
        };
        let ok = !dest.is_null() && {
            unsafe { CGImageDestinationAddImage(dest, image, std::ptr::null()) };
            unsafe { CGImageDestinationFinalize(dest) }
        };
        for cf in [dest, ty, url, image] {
            if !cf.is_null() {
                unsafe { CFRelease(cf) };
            }
        }
        if ok {
            Ok(size)
        } else {
            Err(format!("cannot write {}", path.display()))
        }
    }
}
