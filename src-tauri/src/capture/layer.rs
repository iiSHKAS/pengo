//! wlr-layer-shell for Pengo's own capture windows (KDE, Sway, Hyprland, river, niri, COSMIC...).
//!
//! GNOME and X11 never reach this file. `libgtk-layer-shell` is loaded at run time, so Pengo
//! still starts on machines that lack it: the capture overlay then reports what is missing.
//!
//! The library replaces parts of libwayland-client by symbol interposition, so it has to be
//! loaded *before* GTK. `preload_if_needed` therefore re-executes the process once with
//! `LD_PRELOAD` on layer-shell desktops, before anything else starts.

use std::ffi::{c_char, c_int, c_void, CString, OsString};
use std::path::PathBuf;
use std::sync::OnceLock;

const SONAME: &str = "libgtk-layer-shell.so.0";
const MARKER: &str = "PENGO_LAYER_PRELOADED";

// GtkLayerShellLayer / Edge / KeyboardMode
const LAYER_OVERLAY: c_int = 3;
const EDGE_LEFT: c_int = 0;
const EDGE_RIGHT: c_int = 1;
const EDGE_TOP: c_int = 2;
const EDGE_BOTTOM: c_int = 3;
const KEYBOARD_EXCLUSIVE: c_int = 1;

struct Lib {
    is_supported: unsafe extern "C" fn() -> c_int,
    init_for_window: unsafe extern "C" fn(*mut c_void),
    set_namespace: unsafe extern "C" fn(*mut c_void, *const c_char),
    set_layer: unsafe extern "C" fn(*mut c_void, c_int),
    set_anchor: unsafe extern "C" fn(*mut c_void, c_int, c_int),
    set_margin: unsafe extern "C" fn(*mut c_void, c_int, c_int),
    set_exclusive_zone: unsafe extern "C" fn(*mut c_void, c_int),
    set_keyboard_mode: unsafe extern "C" fn(*mut c_void, c_int),
    set_monitor: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

// SAFETY: plain function pointers into a library that is never unloaded.
unsafe impl Send for Lib {}
unsafe impl Sync for Lib {}

static LIB: OnceLock<Result<Lib, String>> = OnceLock::new();

fn open(name: &str) -> *mut c_void {
    let Ok(c) = CString::new(name) else { return std::ptr::null_mut() };
    unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_GLOBAL) }
}

fn load() -> Result<&'static Lib, String> {
    LIB.get_or_init(|| unsafe {
        let mut handle = open(SONAME);
        if handle.is_null() {
            handle = open("libgtk-layer-shell.so");
        }
        if handle.is_null() {
            return Err(format!("{SONAME} is not installed (package gtk-layer-shell / libgtk-layer-shell0)"));
        }
        macro_rules! sym {
            ($name:literal) => {{
                let p = libc::dlsym(handle, concat!($name, "\0").as_ptr() as *const c_char);
                if p.is_null() {
                    return Err(format!("{SONAME} lacks {}", $name));
                }
                std::mem::transmute(p)
            }};
        }
        Ok(Lib {
            is_supported: sym!("gtk_layer_is_supported"),
            init_for_window: sym!("gtk_layer_init_for_window"),
            set_namespace: sym!("gtk_layer_set_namespace"),
            set_layer: sym!("gtk_layer_set_layer"),
            set_anchor: sym!("gtk_layer_set_anchor"),
            set_margin: sym!("gtk_layer_set_margin"),
            set_exclusive_zone: sym!("gtk_layer_set_exclusive_zone"),
            set_keyboard_mode: sym!("gtk_layer_set_keyboard_mode"),
            set_monitor: sym!("gtk_layer_set_monitor"),
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// True when the library is present and GDK is talking to a compositor that offers layer shell.
/// Call on the GTK main thread (after GTK started).
pub fn ready() -> Result<(), String> {
    let lib = load()?;
    if unsafe { (lib.is_supported)() } == 0 {
        return Err("this compositor does not offer the layer-shell protocol to GTK".into());
    }
    Ok(())
}

/// Turns a not-yet-shown GTK window into a full-screen overlay layer on `monitor`
/// (a `GdkMonitor*`; null lets the compositor pick). Main thread only.
///
/// # Safety
/// `window` must be a valid, unrealized `GtkWindow*` and `monitor` null or a valid `GdkMonitor*`.
pub unsafe fn make_overlay(window: *mut c_void, monitor: *mut c_void, namespace: &str) -> Result<(), String> {
    let lib = load()?;
    if (lib.is_supported)() == 0 {
        return Err("layer shell is not available in this session".into());
    }
    (lib.init_for_window)(window);
    if let Ok(ns) = CString::new(namespace) {
        (lib.set_namespace)(window, ns.as_ptr());
    }
    (lib.set_layer)(window, LAYER_OVERLAY);
    if !monitor.is_null() {
        (lib.set_monitor)(window, monitor);
    }
    for edge in [EDGE_LEFT, EDGE_RIGHT, EDGE_TOP, EDGE_BOTTOM] {
        (lib.set_anchor)(window, edge, 1);
        (lib.set_margin)(window, edge, 0);
    }
    // -1: ignore other surfaces' reserved zones, so panels are covered like the rest of the screen.
    (lib.set_exclusive_zone)(window, -1);
    (lib.set_keyboard_mode)(window, KEYBOARD_EXCLUSIVE);
    Ok(())
}

// ------------------------------------------------------------ pre-load

fn candidate_dirs() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(appdir) = std::env::var_os("APPDIR") {
        let base = PathBuf::from(appdir).join("usr/lib");
        dirs.push(base.clone());
        dirs.push(base.join("x86_64-linux-gnu"));
    }
    for d in [
        "/usr/lib", "/usr/lib64", "/lib", "/lib64", "/usr/lib/x86_64-linux-gnu", "/usr/lib/aarch64-linux-gnu",
        "/lib/x86_64-linux-gnu", "/usr/local/lib", "/usr/local/lib64",
    ] {
        dirs.push(PathBuf::from(d));
    }
    dirs
}

fn find_library() -> Option<PathBuf> {
    candidate_dirs().into_iter().map(|d| d.join(SONAME)).find(|p| p.exists())
}

/// Wayland session whose desktop is not GNOME-like (those use the Shell extension instead).
fn wants_layer_shell_session() -> bool {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default().to_lowercase();
    let wayland = session == "wayland" || (session.is_empty() && std::env::var_os("WAYLAND_DISPLAY").is_some());
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    wayland && !(desktop.contains("gnome") || desktop.contains("zorin") || desktop.contains("ubuntu"))
}

/// Must run first in `main`, before GTK or Wayland are touched. Does nothing on GNOME, on X11,
/// without the library, or when the compositor has no layer shell.
pub fn preload_if_needed() {
    if let Some(original) = std::env::var_os(MARKER) {
        // Second life of the process: hand children (python helper, notify-send...) the
        // environment the user started with, minus our preload.
        std::env::remove_var(MARKER);
        if original.is_empty() {
            std::env::remove_var("LD_PRELOAD");
        } else {
            std::env::set_var("LD_PRELOAD", original);
        }
        return;
    }
    if !wants_layer_shell_session() {
        return;
    }
    let Some(lib) = find_library() else { return };
    if !super::wayland::caps().is_some_and(|c| c.layer_shell) {
        return;
    }
    let original = std::env::var_os("LD_PRELOAD").unwrap_or_default();
    let mut preload = OsString::from(lib);
    if !original.is_empty() {
        preload.push(":");
        preload.push(&original);
    }
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
        Some(clean) => PathBuf::from(clean),
        None => exe,
    };
    let err = std::process::Command::new(exe)
        .args(std::env::args_os().skip(1))
        .env("LD_PRELOAD", preload)
        .env(MARKER, original)
        .exec();
    eprintln!("pengo: could not restart with layer-shell support: {err}");
}
