//! Window geometry and pointer position on Wayland desktops that have layer shell.
//!
//! Wayland itself never tells a client where other windows are, so each compositor family
//! is asked through its own native IPC: Sway (i3 IPC socket), Hyprland (control socket) and
//! KDE Plasma (a one-shot KWin script that reports back over D-Bus). Where nothing is
//! available the capture still works for regions and whole screens, just without
//! "click a window" picking.
//!
//! Coordinates are the compositor's logical, global layout, like `wayland::Output`.

use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::Duration;

#[derive(Clone, Debug, Default)]
pub struct Win {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub title: String,
    pub app: String,
    pub active: bool,
}

#[derive(Default, Debug)]
pub struct Snapshot {
    /// Visible windows, topmost first.
    pub windows: Vec<Win>,
    pub pointer: Option<(i32, i32)>,
    /// Name of the output that has keyboard focus (when the compositor says).
    pub focus_output: Option<String>,
}

pub fn snapshot() -> Snapshot {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
    let mut snap = if std::env::var_os("SWAYSOCK").is_some() {
        sway().unwrap_or_default()
    } else if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        hyprland().unwrap_or_default()
    } else if desktop.contains("kde") {
        kde().unwrap_or_default()
    } else {
        Snapshot::default()
    };
    // Pengo's own windows are never a capture target (and are hidden or excluded from the frame).
    snap.windows.retain(|w| !w.app.eq_ignore_ascii_case("pengo"));
    snap
}

fn int(v: &Value, k: &str) -> i32 {
    v.get(k).and_then(Value::as_f64).unwrap_or(0.0).round() as i32
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").to_string()
}

// ------------------------------------------------------------------ Sway

fn sway_request(kind: u32, payload: &str) -> Option<Value> {
    let path = std::env::var_os("SWAYSOCK")?;
    let mut s = UnixStream::connect(path).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    let mut msg = Vec::with_capacity(14 + payload.len());
    msg.extend_from_slice(b"i3-ipc");
    msg.extend_from_slice(&(payload.len() as u32).to_ne_bytes());
    msg.extend_from_slice(&kind.to_ne_bytes());
    msg.extend_from_slice(payload.as_bytes());
    s.write_all(&msg).ok()?;
    let mut head = [0u8; 14];
    s.read_exact(&mut head).ok()?;
    let len = u32::from_ne_bytes(head[6..10].try_into().ok()?) as usize;
    let mut body = vec![0u8; len];
    s.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

fn sway() -> Option<Snapshot> {
    let tree = sway_request(4, "")?; // GET_TREE
    let mut snap = Snapshot::default();
    let mut floating = Vec::new();
    let mut tiled = Vec::new();
    for output in tree.get("nodes").and_then(Value::as_array).into_iter().flatten() {
        let name = text(output, "name");
        if name == "__i3" {
            continue;
        }
        walk_sway(output, &name, false, &mut floating, &mut tiled, &mut snap);
    }
    // Floating windows sit above the tiled ones.
    snap.windows = floating.into_iter().chain(tiled).collect();
    Some(snap)
}

fn walk_sway(node: &Value, output: &str, floating: bool, fl: &mut Vec<Win>, tl: &mut Vec<Win>, snap: &mut Snapshot) {
    let tiled_children = node.get("nodes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let float_children = node.get("floating_nodes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    if tiled_children.is_empty() && float_children.is_empty() {
        let is_window = node.get("pid").is_some_and(|p| !p.is_null()) || node.get("app_id").is_some_and(|a| !a.is_null());
        if !is_window || node.get("visible").and_then(Value::as_bool) != Some(true) {
            return;
        }
        let rect = node.get("rect").cloned().unwrap_or_default();
        let deco = node.get("deco_rect").cloned().unwrap_or_default();
        let (mut y, mut h) = (int(&rect, "y"), int(&rect, "height"));
        let bar = int(&deco, "height");
        if bar > 0 && int(&deco, "y") <= y {
            y -= bar;
            h += bar;
        }
        let app = node
            .get("app_id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| node.get("window_properties").map(|p| text(p, "class")))
            .unwrap_or_default();
        let win = Win {
            x: int(&rect, "x"),
            y,
            w: int(&rect, "width"),
            h,
            title: text(node, "name"),
            app,
            active: node.get("focused").and_then(Value::as_bool).unwrap_or(false),
        };
        if win.active {
            snap.focus_output = Some(output.to_string());
        }
        if floating || text(node, "type") == "floating_con" { fl.push(win) } else { tl.push(win) }
        return;
    }
    for child in tiled_children {
        walk_sway(child, output, floating, fl, tl, snap);
    }
    for child in float_children {
        walk_sway(child, output, true, fl, tl, snap);
    }
}

// -------------------------------------------------------------- Hyprland

fn hypr_request(command: &str) -> Option<Value> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")?;
    let signature = std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE")?;
    let path = std::path::PathBuf::from(runtime).join("hypr").join(signature).join(".socket.sock");
    let mut s = UnixStream::connect(path).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    s.write_all(command.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    serde_json::from_str(&out).ok()
}

fn hyprland() -> Option<Snapshot> {
    let clients = hypr_request("j/clients")?;
    let monitors = hypr_request("j/monitors").unwrap_or_default();
    let mut visible_ws: Vec<i64> = Vec::new();
    let mut snap = Snapshot::default();
    for m in monitors.as_array().into_iter().flatten() {
        for key in ["activeWorkspace", "specialWorkspace"] {
            if let Some(id) = m.get(key).and_then(|w| w.get("id")).and_then(Value::as_i64) {
                if id != 0 {
                    visible_ws.push(id);
                }
            }
        }
        if m.get("focused").and_then(Value::as_bool) == Some(true) {
            snap.focus_output = Some(text(m, "name"));
        }
    }
    let mut list: Vec<(bool, i64, Win)> = Vec::new();
    for c in clients.as_array().into_iter().flatten() {
        let ws = c.get("workspace").and_then(|w| w.get("id")).and_then(Value::as_i64).unwrap_or(0);
        let mapped = c.get("mapped").and_then(Value::as_bool).unwrap_or(true);
        let hidden = c.get("hidden").and_then(Value::as_bool).unwrap_or(false);
        if !mapped || hidden || !visible_ws.contains(&ws) {
            continue;
        }
        let at = c.get("at").and_then(Value::as_array).cloned().unwrap_or_default();
        let size = c.get("size").and_then(Value::as_array).cloned().unwrap_or_default();
        let n = |a: &[Value], i: usize| a.get(i).and_then(Value::as_f64).unwrap_or(0.0).round() as i32;
        let focus_rank = c.get("focusHistoryID").and_then(Value::as_i64).unwrap_or(99);
        let win = Win {
            x: n(&at, 0),
            y: n(&at, 1),
            w: n(&size, 0),
            h: n(&size, 1),
            title: text(c, "title"),
            app: text(c, "class"),
            active: focus_rank == 0,
        };
        let floating = c.get("floating").and_then(Value::as_bool).unwrap_or(false);
        list.push((floating, focus_rank, win));
    }
    // Floating first, then the most recently focused.
    list.sort_by_key(|(floating, rank, _)| (!*floating, *rank));
    snap.windows = list.into_iter().map(|(_, _, w)| w).collect();
    if let Some(c) = hypr_request("j/cursorpos") {
        snap.pointer = Some((int(&c, "x"), int(&c, "y")));
    }
    Some(snap)
}

// ------------------------------------------------------------------- KDE

const KWIN_SCRIPT: &str = r#"
(function () {
  var all = (typeof workspace.windowList === "function") ? workspace.windowList() : workspace.clientList();
  var order = workspace.stackingOrder || all;
  var desktop = workspace.currentDesktop;
  var out = [];
  for (var i = 0; i < order.length; i++) {
    var w = order[i];
    try {
      if (!w || w.deleted || w.minimized || !(w.normalWindow || w.dialog)) continue;
      if (w.skipSwitcher && w.skipTaskbar) continue;
      if (!w.onAllDesktops && w.desktops && desktop) {
        var here = false;
        for (var d = 0; d < w.desktops.length; d++) if (w.desktops[d] === desktop) here = true;
        if (!here) continue;
      }
      var g = w.frameGeometry;
      out.push({ x: g.x, y: g.y, w: g.width, h: g.height, title: String(w.caption || ""),
                 app: String(w.resourceClass || w.desktopFileName || ""), active: !!w.active });
    } catch (e) {}
  }
  out.reverse();   // stacking order runs bottom to top
  var c = workspace.cursorPos;
  var screen = "";
  try { screen = workspace.activeScreen ? String(workspace.activeScreen.name) : ""; } catch (e) {}
  callDBus("@SERVICE@", "/Windows", "dev.sonux.Pengo.Windows", "Report",
           JSON.stringify({ windows: out, cursor: { x: c.x, y: c.y }, screen: screen }));
})();
"#;

static KDE_TX: Mutex<Option<mpsc::Sender<String>>> = Mutex::new(None);
static KDE_BUS: OnceLock<Option<zbus::blocking::Connection>> = OnceLock::new();

struct Receiver;

#[zbus::interface(name = "dev.sonux.Pengo.Windows")]
impl Receiver {
    fn report(&self, json: String) {
        if let Some(tx) = KDE_TX.lock().unwrap().as_ref() {
            let _ = tx.send(json);
        }
    }
}

/// One service name per process: another Pengo (or a test tool) can neither take it from us nor
/// keep us from getting it.
fn kde_service() -> String {
    format!("dev.sonux.Pengo.Windows.p{}", std::process::id())
}

fn kde_bus() -> Option<&'static zbus::blocking::Connection> {
    KDE_BUS
        .get_or_init(|| {
            zbus::blocking::connection::Builder::session()
                .ok()?
                .name(kde_service())
                .ok()?
                .serve_at("/Windows", Receiver)
                .ok()?
                .build()
                .ok()
        })
        .as_ref()
}

fn kde() -> Option<Snapshot> {
    let bus = kde_bus()?;
    let (tx, rx) = mpsc::channel();
    *KDE_TX.lock().unwrap() = Some(tx);
    // A fresh plugin name every time: KWin unloads asynchronously, and reusing a name that is still
    // being unloaded makes the next load fail.
    static CALLS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let plugin = format!("pengo-windows-{}-{}", std::process::id(), CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let path = std::env::temp_dir().join(format!("{plugin}.js"));
    std::fs::write(&path, KWIN_SCRIPT.replace("@SERVICE@", &kde_service())).ok()?;
    let result = (|| -> Option<Snapshot> {
        let reply = bus
            .call_method(
                Some("org.kde.KWin"),
                "/Scripting",
                Some("org.kde.kwin.Scripting"),
                "loadScript",
                &(path.to_string_lossy().as_ref(), plugin.as_str()),
            )
            .ok()?;
        let id: i32 = reply.body().deserialize().ok()?;
        if id < 0 {
            return None;
        }
        // KWin 6 exposes the script at /Scripting/Script<id>; Plasma 5 used /<id>.
        let ran = bus
            .call_method(Some("org.kde.KWin"), format!("/Scripting/Script{id}"), Some("org.kde.kwin.Script"), "run", &())
            .or_else(|_| bus.call_method(Some("org.kde.KWin"), format!("/{id}"), Some("org.kde.kwin.Script"), "run", &()));
        ran.ok()?;
        let json = rx.recv_timeout(Duration::from_millis(1500)).ok()?;
        let v: Value = serde_json::from_str(&json).ok()?;
        let mut snap = Snapshot::default();
        for w in v.get("windows").and_then(Value::as_array).into_iter().flatten() {
            let (ww, hh) = (int(w, "w"), int(w, "h"));
            if ww < 8 || hh < 8 {
                continue;
            }
            snap.windows.push(Win {
                x: int(w, "x"),
                y: int(w, "y"),
                w: ww,
                h: hh,
                title: text(w, "title"),
                app: text(w, "app"),
                active: w.get("active").and_then(Value::as_bool).unwrap_or(false),
            });
        }
        if let Some(c) = v.get("cursor") {
            snap.pointer = Some((int(c, "x"), int(c, "y")));
        }
        let screen = text(&v, "screen");
        if !screen.is_empty() {
            snap.focus_output = Some(screen);
        }
        Some(snap)
    })();
    let _ = bus.call_method(Some("org.kde.KWin"), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &(plugin.as_str(),));
    let _ = std::fs::remove_file(&path);
    *KDE_TX.lock().unwrap() = None;
    result
}
