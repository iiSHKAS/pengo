//! Capture flow for Wayland desktops with layer shell (KDE, Sway, Hyprland, river, niri, COSMIC...).
//!
//! 1. One full-screen layer-shell window per output (`ui/overlay-layer.html`) is built at start-up
//!    and kept hidden with its page loaded, so a capture never waits for a web view to start.
//! 2. On a capture every output is frozen through `wayland` (protocols first, KWin / portal /
//!    Spectacle last); the pages receive the pixels, draw them and ask to be shown. The page
//!    handles window picking, region selection and the drawing tools.
//! 3. The page answers with a plain selection (Rust crops the frozen frame) or, when the user
//!    drew something, with the finished PNG. The windows are hidden again, not destroyed.

use super::{layer, restore_main, save_png, save_rgba, wayland, wm, x11::WinRect};
use crate::{log, AppState};
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// Frozen frames of the capture in progress, plus the window layout seen at that moment.
pub struct Session {
    shots: Vec<wayland::Shot>,
    windows: Vec<wm::Win>,
    generation: u64,
}

#[derive(Serialize)]
pub struct LayerState {
    index: usize,
    /// Changes with every capture; lets a page ignore a second "begin" for the same one.
    token: u64,
    width: u32,
    height: u32,
    /// Logical size of the output, for a page whose window is not mapped yet.
    lw: i32,
    lh: i32,
    output: String,
    windows: Vec<WinRect>,
}

#[derive(Deserialize)]
pub struct Pick {
    pub output: usize,
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
    pub label: String,
}

static READY: OnceLock<Result<(), String>> = OnceLock::new();
/// Start time (ms since the epoch) of the capture in progress, 0 when idle. A capture that has
/// been stuck for ten seconds no longer blocks the next one.
static BUSY_SINCE: AtomicU64 = AtomicU64::new(0);

struct Busy(u64);

fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(1).max(1)
}

impl Busy {
    fn try_begin() -> Option<Busy> {
        let now = now_ms();
        let since = BUSY_SINCE.load(Ordering::SeqCst);
        if since != 0 && now.saturating_sub(since) < 10_000 {
            return None;
        }
        BUSY_SINCE.compare_exchange(since, now, Ordering::SeqCst, Ordering::SeqCst).ok().map(|_| Busy(now))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        // Only the owner frees it: a taken-over capture must not release its successor's claim.
        let _ = BUSY_SINCE.compare_exchange(self.0, 0, Ordering::SeqCst, Ordering::SeqCst);
    }
}
/// The outputs the pre-built windows were made for.
static WARM: Mutex<Vec<wayland::Output>> = Mutex::new(Vec::new());
static GENERATION: AtomicU64 = AtomicU64::new(0);
/// True while the page has a text box open: keys then belong to the box.
static TYPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_typing(active: bool) {
    TYPING.store(active, Ordering::Relaxed);
}
static STARTED: Mutex<Option<std::time::Instant>> = Mutex::new(None);

thread_local! {
    /// GTK style providers of the overlay windows (GTK main thread only).
    static BACKGROUNDS: RefCell<HashMap<String, gtk::CssProvider>> = RefCell::new(HashMap::new());
}

/// Checks layer-shell support once, on the GTK main thread (called from `setup`).
pub fn init_on_main_thread() {
    let r = layer::ready();
    if let Err(e) = &r {
        eprintln!("[pengo] layer shell unavailable: {e}");
    }
    let _ = READY.set(r);
}

pub fn ready() -> Result<(), String> {
    READY.get().cloned().unwrap_or_else(|| Err("layer shell has not been checked yet".into()))
}

fn label_for(i: usize) -> String {
    if i == 0 { "overlay".into() } else { format!("overlay-{i}") }
}

/// Like `hide_main_for_capture`, but waits only a few frames for the compositor to unmap the
/// window instead of 280 ms (the shared version is tuned for GNOME's slower animation).
fn hide_main_quickly(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        if w.is_visible().unwrap_or(false) && !w.is_minimized().unwrap_or(false) {
            app.state::<AppState>().restore_main.store(true, Ordering::Relaxed);
            let _ = w.hide();
            std::thread::sleep(Duration::from_millis(110));
        }
    }
}

fn overlay_windows(app: &AppHandle) -> Vec<WebviewWindow> {
    app.webview_windows()
        .into_iter()
        .filter(|(label, _)| label == "overlay" || label.starts_with("overlay-"))
        .map(|(_, w)| w)
        .collect()
}

/// Hides the windows; they stay loaded for the next capture.
fn hide_all(app: &AppHandle) {
    for w in overlay_windows(app) {
        let _ = w.hide();
    }
}

fn is_open(app: &AppHandle) -> bool {
    app.state::<AppState>().layer.lock().unwrap().is_some()
}

/// Builds the hidden windows shortly after start-up, off the critical path.
pub fn warm(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(1500));
        let _guard = loop {
            if let Some(g) = Busy::try_begin() {
                break g;
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        match wayland::outputs() {
            Ok(outputs) => {
                if let Err(e) = ensure_windows(&app, &outputs) {
                    log(&app, format!("could not prepare the capture overlay: {e}"));
                }
            }
            Err(e) => log(&app, format!("could not list the outputs: {e}")),
        }
    });
}

/// Makes the hidden windows match `outputs`, rebuilding them only when the monitors changed.
fn ensure_windows(app: &AppHandle, outputs: &[wayland::Output]) -> Result<(), String> {
    let mut warm = WARM.lock().unwrap();
    let existing = overlay_windows(app);
    if *warm == outputs && existing.len() == outputs.len() {
        return Ok(());
    }
    for w in existing {
        let _ = w.destroy();
    }
    warm.clear();
    for (i, output) in outputs.iter().enumerate() {
        open_window(app, i, output)?;
    }
    *warm = outputs.to_vec();
    Ok(())
}

// ------------------------------------------------------------------ start

pub fn start(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let Some(_guard) = Busy::try_begin() else { return };
        if is_open(&app) {
            return;
        }
        if let Err(e) = run(&app) {
            log(&app, format!("capture failed: {e}"));
            *app.state::<AppState>().layer.lock().unwrap() = None;
            hide_all(&app);
            restore_main(&app);
        }
    });
}

fn run(app: &AppHandle) -> Result<(), String> {
    let t0 = std::time::Instant::now();
    *STARTED.lock().unwrap() = Some(t0);
    ready().map_err(|e| format!("the capture overlay needs layer shell: {e}"))?;
    // Ask the compositor about windows while the frame is being copied; the overlay does not wait
    // for the answer (picking a window is only possible a moment later).
    let windows = std::thread::spawn(move || {
        let snapshot = wm::snapshot();
        (snapshot, t0.elapsed().as_millis())
    });
    let shots = match wayland::grab_kwin() {
        // KWin leaves Pengo's own windows out of the picture and the overlay covers them, so the
        // main window is left alone: nothing to hide, nothing to wait for, and a window the user
        // minimised stays minimised afterwards.
        Some(shots) => shots,
        None => {
            hide_main_quickly(app);
            wayland::grab_all()?
        }
    };
    let t_grab = t0.elapsed().as_millis();
    let route = wayland::last_route();

    let outputs: Vec<wayland::Output> = shots.iter().map(|s| s.output.clone()).collect();
    ensure_windows(app, &outputs)?;

    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let count = shots.len();
    let backdrops: Vec<image::RgbaImage> = shots.iter().map(|s| s.img.clone()).collect();
    *app.state::<AppState>().layer.lock().unwrap() = Some(Session { shots, windows: Vec::new(), generation });
    let late = app.clone();
    std::thread::spawn(move || {
        let Ok((snapshot, took)) = windows.join() else { return };
        let state = late.state::<AppState>();
        let mut guard = state.layer.lock().unwrap();
        let current = match guard.as_mut() {
            Some(session) if session.generation == generation => {
                session.windows = snapshot.windows;
                true
            }
            _ => false,
        };
        drop(guard);
        if current {
            log(&late, format!("timing: windows listed {took} ms after the key"));
            for i in 0..count {
                let _ = late.emit_to(label_for(i), "layer-windows", ());
            }
        }
    });
    // The pages start at once; they need the pixels, not the PNG below.
    for i in 0..count {
        let _ = app.emit_to(label_for(i), "layer-begin", ());
    }
    log(app, format!("timing: frame {t_grab} ms via {route}, pages told {} ms after the key", t0.elapsed().as_millis()));

    // Meanwhile GTK gets the frozen frame as the window background, so even a slow first paint
    // of the page shows the picture instead of an empty surface.
    let backdrop_app = app.clone();
    std::thread::spawn(move || {
        let cache = backdrop_app.state::<AppState>().cache_dir.clone();
        if std::fs::create_dir_all(&cache).is_err() {
            return;
        }
        for (i, img) in backdrops.iter().enumerate() {
            let path = cache.join(format!("frozen-{i}.png"));
            if write_frozen(&path, img).is_err() {
                continue;
            }
            if let Some(w) = backdrop_app.get_webview_window(&label_for(i)) {
                let label = label_for(i);
                let _ = w.run_on_main_thread(move || refresh_background(&label, &path));
            }
        }
    });

    // Only covers a page that never answers: the overlay must not stay invisible forever.
    let watchdog = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(4));
        let current = watchdog.state::<AppState>().layer.lock().unwrap().as_ref().map(|s| s.generation);
        if current == Some(generation) {
            for w in overlay_windows(&watchdog) {
                if !w.is_visible().unwrap_or(true) {
                    show_ready(&w);
                }
            }
        }
    });
    Ok(())
}

fn write_frozen(path: &std::path::Path, img: &image::RgbaImage) -> Result<(), String> {
    let f = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| e.to_string())?);
    let enc = image::codecs::png::PngEncoder::new_with_quality(
        f,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::NoFilter,
    );
    image::ImageEncoder::write_image(enc, img.as_raw(), img.width(), img.height(), image::ExtendedColorType::Rgba8)
        .map_err(|e| e.to_string())
}

fn open_window(app: &AppHandle, index: usize, output: &wayland::Output) -> Result<(), String> {
    let label = label_for(index);
    let win = WebviewWindowBuilder::new(app, &label, WebviewUrl::App("overlay-layer.html".into()))
        .title("Pengo capture")
        .decorations(false)
        .resizable(false)
        .skip_taskbar(true)
        .inner_size(output.w.max(1) as f64, output.h.max(1) as f64)
        .visible(false)
        .build()
        .map_err(|e| e.to_string())?;
    // Layer shell must be set up on the GTK thread before the window is first shown.
    let (tx, rx) = mpsc::channel();
    let target = output.clone();
    let handle = win.clone();
    win.run_on_main_thread(move || {
        let _ = tx.send(attach(&handle, &target));
    })
    .map_err(|e| e.to_string())?;
    rx.recv_timeout(Duration::from_secs(5)).map_err(|_| "layer shell setup timed out".to_string())??;
    // A transparent web view lets the window's own background (the frozen frame) show through
    // until the page has painted.
    let webview: &tauri::Webview = win.as_ref();
    let _ = webview.set_background_color(Some(tauri::window::Color(0, 0, 0, 0)));
    Ok(())
}

/// Shows the frozen frame as the GTK window background (main thread).
fn refresh_background(label: &str, frozen: &std::path::Path) {
    use gtk::prelude::CssProviderExt;
    let uri = frozen.to_string_lossy().replace('%', "%25").replace(' ', "%20").replace('"', "%22").replace('\\', "%5C");
    let css = format!(
        "window {{ background-color: #000; background-image: url(\"file://{uri}\"); background-size: 100% 100%; background-repeat: no-repeat; }}"
    );
    BACKGROUNDS.with(|b| {
        if let Some(provider) = b.borrow().get(label) {
            let _ = provider.load_from_data(css.as_bytes());
        }
    });
}

/// The overlay page has drawn its frame: map the layer surface.
pub fn show_ready(window: &WebviewWindow) {
    // A late answer from a capture that was already cancelled must not bring the overlay back.
    if !is_open(window.app_handle()) {
        return;
    }
    let since = STARTED.lock().unwrap().map(|t| t.elapsed().as_millis()).unwrap_or(0);
    log(window.app_handle(), format!("timing: overlay {} shown {since} ms after the key", window.label()));
    let _ = window.show();
    let window = window.clone();
    // Keyboard focus is granted only once the compositor has mapped the surface, and the
    // web view inside needs it too, or Esc / Ctrl+Z never reach the page.
    std::thread::spawn(move || {
        for delay in [30u64, 150, 400] {
            std::thread::sleep(Duration::from_millis(delay));
            let _ = window.set_focus();
            let webview: &tauri::Webview = window.as_ref();
            let _ = webview.set_focus();
        }
    });
}

/// GTK main thread only.
fn attach(win: &WebviewWindow, output: &wayland::Output) -> Result<(), String> {
    use gtk::prelude::*;
    let gtk_window = win.gtk_window().map_err(|e| e.to_string())?;
    let provider = gtk::CssProvider::new();
    if provider.load_from_data(b"window { background-color: #000; }").is_ok() {
        gtk_window.style_context().add_provider(&provider, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION);
        BACKGROUNDS.with(|b| b.borrow_mut().insert(win.label().to_string(), provider));
    }
    // The first key press after the window is shown again never reaches the page through WebKit
    // (GTK receives it, WebKit drops it). The few keys the overlay needs are taken here and
    // handed to the page directly.
    let handle = win.clone();
    gtk_window.connect_key_press_event(move |_, ev| forward_key(&handle, ev, true));
    let handle = win.clone();
    gtk_window.connect_key_release_event(move |_, ev| forward_key(&handle, ev, false));
    let monitor = find_monitor(&gtk_window, output);
    unsafe { layer::make_overlay(gtk_window.as_ptr() as *mut c_void, monitor, "pengo-capture") }
}

fn forward_key(win: &WebviewWindow, ev: &gtk::gdk::EventKey, down: bool) -> gtk::glib::Propagation {
    use gtk::gdk::keys::constants as k;
    use gtk::glib::Propagation::{Proceed, Stop};
    let key = ev.keyval();
    let typing = TYPING.load(Ordering::Relaxed);
    let ctrl = ev.state().contains(gtk::gdk::ModifierType::CONTROL_MASK);
    let name = if key == k::Escape {
        "Escape"
    } else if key == k::Shift_L || key == k::Shift_R {
        "Shift"
    } else if !typing && key == k::space {
        " "
    } else if !typing && (key == k::Return || key == k::KP_Enter) {
        "Enter"
    } else if !typing && ctrl && (key == k::z || key == k::Z) {
        "z"
    } else {
        return Proceed;
    };
    // Shift must still reach a text box as a modifier of the letters typed; only its own
    // press / release is mirrored.
    let _ = win.eval(format!(
        "window.__pengoKey && window.__pengoKey('{}', {:?}, {})",
        if down { "down" } else { "up" },
        name,
        ctrl
    ));
    if name == "Shift" { Proceed } else { Stop }
}

/// The `GdkMonitor*` for a compositor output: by geometry, then by origin, then by order.
fn find_monitor(window: &gtk::ApplicationWindow, output: &wayland::Output) -> *mut c_void {
    use gtk::prelude::*;
    let display = window.display();
    let count = display.n_monitors();
    let mut by_origin = None;
    for i in 0..count {
        let Some(m) = display.monitor(i) else { continue };
        let g = m.geometry();
        if g.x() == output.x && g.y() == output.y {
            if g.width() == output.w && g.height() == output.h {
                return m.as_ptr() as *mut c_void;
            }
            by_origin.get_or_insert(m);
        }
    }
    if let Some(m) = by_origin {
        return m.as_ptr() as *mut c_void;
    }
    std::ptr::null_mut()
}

// ----------------------------------------------------------- page commands

fn index_of(label: &str) -> usize {
    label.strip_prefix("overlay-").and_then(|n| n.parse().ok()).unwrap_or(0)
}

/// Frozen frame and pickable windows for the overlay window that asks.
pub fn state(app: &AppHandle, label: &str) -> Result<LayerState, String> {
    let st = app.state::<AppState>();
    let guard = st.layer.lock().unwrap();
    let session = guard.as_ref().ok_or("no frozen frame")?;
    let i = index_of(label);
    let shot = session.shots.get(i).ok_or("no frozen frame for this output")?;
    let (w, h) = (shot.img.width() as i32, shot.img.height() as i32);
    let (sx, sy) = (shot.scale(), shot.img.height() as f64 / shot.output.h.max(1) as f64);
    let mut windows = Vec::new();
    for win in &session.windows {
        // Logical global coordinates -> pixels of this output's frozen frame, clipped to it.
        let x0 = (((win.x - shot.output.x) as f64 * sx).round() as i32).max(0);
        let y0 = (((win.y - shot.output.y) as f64 * sy).round() as i32).max(0);
        let x1 = ((((win.x + win.w) - shot.output.x) as f64 * sx).round() as i32).min(w);
        let y1 = ((((win.y + win.h) - shot.output.y) as f64 * sy).round() as i32).min(h);
        if x1 - x0 < 8 || y1 - y0 < 8 {
            continue;
        }
        windows.push(WinRect { x: x0, y: y0, w: x1 - x0, h: y1 - y0, title: win.title.clone(), app: win.app.clone() });
    }
    Ok(LayerState {
        index: i,
        token: session.generation,
        width: w as u32,
        height: h as u32,
        lw: shot.output.w,
        lh: shot.output.h,
        output: shot.output.name.clone(),
        windows,
    })
}

/// Raw RGBA pixels (width x height x 4) of the frozen frame of the window that asks.
pub fn frame(app: &AppHandle, label: &str) -> Result<Vec<u8>, String> {
    let st = app.state::<AppState>();
    let guard = st.layer.lock().unwrap();
    let session = guard.as_ref().ok_or("no frozen frame")?;
    session.shots.get(index_of(label)).map(|s| s.img.as_raw().clone()).ok_or_else(|| "no frozen frame for this output".to_string())
}

fn finish_session(app: &AppHandle) -> Option<Session> {
    let st = app.state::<AppState>();
    let session = st.layer.lock().unwrap().take();
    hide_all(app);
    if let Some(s) = &session {
        // The pages have read their frame long ago; the PNGs are not needed any more.
        for i in 0..s.shots.len() {
            let _ = std::fs::remove_file(st.cache_dir.join(format!("frozen-{i}.png")));
        }
    }
    session
}

/// The user picked an area / window / screen, or cancelled (`None`).
pub fn done(app: &AppHandle, pick: Option<Pick>) {
    let session = finish_session(app);
    let (Some(pick), Some(session)) = (pick, session) else {
        restore_main(app);
        return;
    };
    let app = app.clone();
    std::thread::spawn(move || {
        match session.shots.get(pick.output).and_then(|s| crop(&s.img, pick.x, pick.y, pick.w, pick.h)) {
            Some(img) => {
                if let Err(e) = save_rgba(&app, &img, &pick.label) {
                    log(&app, format!("capture failed: {e}"));
                }
            }
            None => log(&app, "empty selection"),
        }
        restore_main(&app);
    });
}

/// The page drew annotations itself and sends the finished PNG.
pub fn finish(app: &AppHandle, png: Vec<u8>, label: &str) {
    let _ = finish_session(app);
    let (app, label) = (app.clone(), label.to_string());
    std::thread::spawn(move || {
        if let Err(e) = save_png(&app, png, &label) {
            log(&app, format!("capture failed: {e}"));
        }
        restore_main(&app);
    });
}

fn crop(img: &image::RgbaImage, x: i64, y: i64, w: i64, h: i64) -> Option<image::RgbaImage> {
    let (iw, ih) = (img.width() as i64, img.height() as i64);
    let (x0, y0) = (x.clamp(0, iw), y.clamp(0, ih));
    let (x1, y1) = ((x + w).clamp(0, iw), (y + h).clamp(0, ih));
    if x1 - x0 < 1 || y1 - y0 < 1 {
        return None;
    }
    Some(image::imageops::crop_imm(img, x0 as u32, y0 as u32, (x1 - x0) as u32, (y1 - y0) as u32).to_image())
}

// ------------------------------------------------------- instant captures

/// Shortcut actions "window" and "screen": no overlay, the target is whatever is under the pointer.
pub fn capture_mode(app: &AppHandle, action: &str) {
    let Some(_guard) = Busy::try_begin() else { return };
    if is_open(app) {
        return;
    }
    let result = (|| -> Result<(), String> {
        let windows = std::thread::spawn(wm::snapshot);
        let shots = wayland::grab_all()?;
        let snap = windows.join().unwrap_or_default();
        let contains = |o: &wayland::Output, x: i32, y: i32| x >= o.x && y >= o.y && x < o.x + o.w && y < o.y + o.h;
        let picked: Option<(usize, image::RgbaImage, String)> = match action {
            "screen" => {
                let by_pointer = snap.pointer.and_then(|(px, py)| shots.iter().position(|s| contains(&s.output, px, py)));
                let by_focus = snap
                    .focus_output
                    .as_ref()
                    .and_then(|name| shots.iter().position(|s| &s.output.name == name));
                let i = by_pointer.or(by_focus).unwrap_or(0);
                shots.get(i).map(|s| (i, s.img.clone(), "screen".to_string()))
            }
            "window" => {
                // Topmost window under the pointer; without pointer information, the focused one.
                let win = snap
                    .pointer
                    .and_then(|(px, py)| snap.windows.iter().find(|w| px >= w.x && py >= w.y && px < w.x + w.w && py < w.y + w.h))
                    .or_else(|| snap.windows.iter().find(|w| w.active));
                let Some(win) = win else {
                    return Err("no window found under the pointer (this desktop may not expose window positions)".into());
                };
                let (cx, cy) = (win.x + win.w / 2, win.y + win.h / 2);
                let i = shots.iter().position(|s| contains(&s.output, cx, cy)).unwrap_or(0);
                let shot = shots.get(i).ok_or("no output")?;
                let (sx, sy) = (shot.scale(), shot.img.height() as f64 / shot.output.h.max(1) as f64);
                let x = ((win.x - shot.output.x) as f64 * sx).round() as i64;
                let y = ((win.y - shot.output.y) as f64 * sy).round() as i64;
                let (w, h) = ((win.w as f64 * sx).round() as i64, (win.h as f64 * sy).round() as i64);
                crop(&shot.img, x, y, w, h).map(|img| (i, img, if win.app.is_empty() { "window".to_string() } else { win.app.clone() }))
            }
            _ => return Ok(()),
        };
        if let Some((_, img, label)) = picked {
            save_rgba(app, &img, &label)?;
        }
        Ok(())
    })();
    if let Err(e) = result {
        log(app, format!("capture failed: {e}"));
    }
}
