# Changelog

## [0.1.5]

- Signed with a new updater key. Installed versions 0.1.4 and older cannot verify this release: install it once manually from the GitHub release; later updates are automatic.

- Add capture on Wayland desktops with layer shell (KDE Plasma, Sway, Hyprland, river, niri, COSMIC): per-output frozen overlay, window and region selection, instant window and screen capture, and the same drawing tools as the GNOME overlay.
- Capture frames through ext-image-copy-capture, wlr-screencopy, the Screenshot portal or Spectacle, whichever the compositor supports.
- Register global shortcuts through the GlobalShortcuts portal on desktops that implement it.
- Use an opaque main window on layer-shell desktops: KWin left parts of a transparent WebKit window unpainted after a hover.
- Keep the layer-shell overlay windows loaded and hidden so a capture shows the overlay within about 100 ms; use KWin's screenshot interface on Plasma.
- Write `pengo.desktop` and its icon when missing so the taskbar shows Pengo's icon.
- Support Shift (square, circle, straight lines) in the layer-shell drawing tools.
- Fix screenshot shelf dragging on layer-shell desktops and make live drawing smoother.
- GNOME and X11 behaviour is unchanged.

## [0.1.3]

- Refresh the library layout while preserving the original dark and light palettes.
- Open previews with one click and remove the redundant details sidebar.
- Show all capture categories in a scrollable strip with mouse-wheel support and overflow indicators.
- Add movable capture controls and a compact shelf with matching lock and close icons.
- Supply missing GTK drag cursor aliases locally and avoid treating cursor-theme warnings as transfer errors.

## [0.1.2]

- Add a floating screenshot shelf with search, multiple selection and native file drag-and-drop.
- Open the shelf with Ctrl+Shift+Space, a configurable shortcut, the tray menu or `pengo --shelf`.
- Support GNOME Wayland, X11 and GTK Layer Shell, with Arabic/English and dark/light themes.
- Keep the shelf hidden until its left-edge position is confirmed, avoiding a flash in the center of the screen.
- Transfer files through the desktop portal so sandboxed browsers can read dropped screenshots.
- Preserve multiple selections when dragging and hide the shelf before taking a screenshot.

## [0.1.1]

- Add instant window and monitor capture shortcuts on X11, including monitor selection under the pointer.
- Show window and screen shortcut settings on X11.
- X11 instant capture support is implemented but not yet tested in an X11 desktop session.

## [0.1.0]

- Screenshot capture, library and editor for X11 and GNOME Wayland.
- Optional evdev fallback for global shortcuts.
- Signed AppImage updates with progress, recovery copy and explicit restart.
