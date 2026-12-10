# Wayland desktops with layer shell

[Project overview](../README.md) · [Development guide](development.md)

Pengo captures on Wayland desktops other than GNOME (KDE Plasma, Sway, Hyprland, river, niri, COSMIC and others) through the `wlr-layer-shell` protocol and standard Wayland protocols. GNOME keeps using the WinProbe Shell extension and X11 keeps its own backend; neither is touched by this code path.

## How a capture works

1. **Freeze.** Pengo freezes every output. The first route the compositor supports wins:
   `ext-image-copy-capture-v1` → `wlr-screencopy-unstable-v1` → the `org.freedesktop.portal.Screenshot` portal → Spectacle (KDE only, tried first there because KWin offers neither protocol and the portal asks for permission the first time).
2. **Overlay.** One full-screen layer-shell window per output (`ui/overlay-layer.html`) shows that output's frozen frame above panels and other windows. It offers:
   - click a window, or drag an area; Space captures the whole output; Esc or right click cancels;
   - the same drawing tools as the GNOME overlay: rectangle, ellipse, line, arrow, pen, marker, text, numbered steps, blur, pixelate and smart eraser, with colour, width and text options; Ctrl+Z undoes.
3. **Save.** A plain selection is cropped in Rust; when something was drawn, the page sends the finished PNG. Both use the normal save pipeline (format, clipboard, notification, editor).

Region selection stays within one monitor. Window picking needs the compositor to tell Pengo where windows are, because Wayland does not:

| Desktop | Windows and pointer |
|---|---|
| Sway | i3 IPC socket (`SWAYSOCK`); focused window stands in for the pointer |
| Hyprland | control socket: `clients`, `monitors`, `cursorpos` |
| KDE Plasma | a one-shot KWin script that reports back over D-Bus |
| Others | none: regions and whole screens work, window picking does not |

## Speed

The overlay windows are built hidden shortly after Pengo starts and keep their page loaded. A capture only copies the frame (about 30 ms on KDE through KWin's screenshot interface), sends the raw pixels to the pages and shows them: roughly 70-110 ms from the key to the overlay in a debug build. The windows are rebuilt only when the monitor layout changes. The cost is one idle web view per monitor.

Until a page has painted, GTK shows the frozen frame as the window's own background, so the first frame is never black.

## Desktop entry

Taskbars and the shortcuts portal identify Pengo by its application ID, `pengo`. If no `pengo.desktop` exists, Pengo writes one (marked `X-Pengo-Generated=true`) and its icon under `~/.local/share`. An entry installed by `scripts/install.sh` or a package is never touched.

## Instant capture

The window and screen shortcuts need no overlay. The screen under the pointer is saved directly; the window capture takes the topmost window under the pointer (the focused one when the pointer position is unknown).

## Global shortcuts

- Desktops whose portal implements `org.freedesktop.portal.GlobalShortcuts` (Plasma, Hyprland, COSMIC): Pengo binds its shortcuts through the portal; no keyboard access is needed. The desktop must know Pengo's application ID, which comes from `pengo.desktop`; run `scripts/install.sh` and start Pengo from the application menu.
- Other compositors (Sway, river, niri...): bind a key in the compositor to `pengo --shortcut region` (or `window`, `screen`, `shelf`). The running instance receives it.
- The optional evdev fallback still works everywhere.

## Runtime requirements

The release AppImage bundles `libgtk-layer-shell` (the release workflow copies it into the AppDir), so users install nothing. Source builds and ordinary installs need it from the distribution:

`libgtk-layer-shell` (Arch `gtk-layer-shell`, Debian/Ubuntu `libgtk-layer-shell0`, Fedora `gtk-layer-shell`). Pengo loads it at run time, so it still starts without it; Settings then reports what is missing.

The library overrides parts of libwayland by symbol interposition, so it has to be loaded before GTK. On these desktops Pengo therefore restarts itself once at launch with `LD_PRELOAD` pointing at the library, and removes the variable again so child processes stay clean. Without the library, or on GNOME and X11, nothing is restarted.

## Source map

| File | Responsibility |
|---|---|
| `src-tauri/src/capture/wayland.rs` | Outputs, frame capture through protocols, portal and Spectacle fallbacks |
| `src-tauri/src/capture/layer.rs` | Run-time loading of gtk-layer-shell, the pre-load restart |
| `src-tauri/src/capture/overlay.rs` | The capture flow, per-output windows, instant capture |
| `src-tauri/src/capture/wm.rs` | Window and pointer positions (Sway, Hyprland, KDE) |
| `src-tauri/src/portal.rs`, `portal_shortcuts.rs` | Portal requests and the GlobalShortcuts session |
| `ui/overlay-layer.html`, `ui/js/overlay-layer.js`, `ui/css/overlay-layer.css` | Selection and drawing page |

## Known limits

- Rotated or flipped outputs are corrected by a best-effort transform that has not been checked on hardware.
- A window that spans two monitors is captured from the monitor holding its centre.
- The protocol routes (`ext-image-copy-capture`, `wlr-screencopy`) and the Sway and Hyprland window providers have only been compiled; KDE is the desktop they were exercised on.
