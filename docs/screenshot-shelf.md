# Screenshot shelf

Press **Ctrl+Shift+Space** to toggle the floating screenshot shelf, or use **Screenshot shelf** in the tray menu. Change or disable the shortcut in Settings → Shortcut. The settings row also has an Open shelf button.

Drag the shelf heading to move it; the position lock button prevents accidental moves. The library also has an Open shelf button.

The shelf lists images in the configured screenshot folder, newest first, and refreshes every two seconds. Search by filename. Use Ctrl+click to select separate images, Shift+click for a range, or Select all / Ctrl+A. Drag a selected thumbnail to a file manager, upload area or application that accepts file drops. Transfers use GTK URI targets, including the FileTransfer portal for sandboxed browsers, with copy semantics, so originals remain in the screenshot folder. Escape, the close button or the shortcut closes the shelf. Starting a capture also closes it to exclude it from screenshots.

The interface supports Arabic/English and dark/light themes. Settings changes to the folder, theme or language close the shelf; reopen it to use the new settings.

## Desktop integration

The embedded Python helper owns a separate GTK 3 window and native drag session, following the overlay process approach in Cliping app. It exits on parent stdin EOF (including parent termination).

- **GNOME Wayland:** the bundled WinProbe extension exposes `ShelfVersion` (v2) / `ShelfPlaced` and initially positions the native GTK window on the left of the pointer's monitor, above normal windows and across workspaces. The client maps transparently and reveals only after the bridge confirms placement and the map animation has finished. Update/reload the Pengo extension through Settings if an older version is installed. Without the bridge, the helper uses managed XWayland with keep-above, matching the reference app's compatibility path.
- **Other Wayland desktops:** GtkLayerShell gives the helper an overlay surface that covers the monitor's work area and never moves; the shelf is a widget inside it (initially at the left, centred vertically) and input outside the shelf passes through to the windows below. Dragging moves the widget, so it follows the pointer exactly. No reserved desktop space; keyboard focus on demand. Global shortcuts still use Pengo's existing supported backends; configure the opt-in evdev fallback or a compositor shortcut to `pengo --shelf` if needed. Capture support is unchanged.
- **X11:** a managed, undecorated, keep-above window on the pointer's monitor.

Runtime requirements: `/usr/bin/python3`, PyGObject, GTK 3 introspection (3.24.37 or later for sandboxed file transfers), GdkPixbuf image loaders; `GtkLayerShell` introspection for non-GNOME Wayland. On Debian/Ubuntu these are `python3-gi gir1.2-gtk-3.0 gir1.2-gtk-layer-shell-0.1`. The helper is embedded in the Rust binary; Python and these system libraries must be installed on the destination machine. From a Flatpak development environment it runs on the host using `flatpak-spawn --host`, like Pengo's existing desktop commands.

Startup failures are reported in Diagnostics and as a UI error when the main window is open. External applications determine which file drops they accept.

## File-drop regression checks

Verify single and multiple selection drops with real pointer events, including an Arabic filename and a filename with spaces and `#`. The receiving application must see all selected files and read their nonzero bytes. A click on an already-selected item defers deselection until button release so dragging preserves the group.

For Flatpak destinations, testing raw `text/uri-list` alone is insufficient: request `application/vnd.portal.filetransfer`, retrieve that token from inside the destination sandbox, and read the resulting `/run/user/.../doc/...` files there. GTK's `drag_source_add_uri_targets()` and `SelectionData.set_uris()` negotiate the portal; no blanket access to Pictures or Flatpak permission override is needed. See the [GTK URI target implementation](https://github.com/GNOME/gtk/blob/gtk-3-24/gtk/gtkselection.c) and [FileTransfer portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.FileTransfer.html).
