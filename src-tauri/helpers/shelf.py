"""Pengo screenshot shelf. GTK owns selection and native file URI drags.
The parent sends settings as one JSON line; EOF ends this process.
"""
import json
import os
from pathlib import Path
import sys
import threading
import tempfile
import configparser


def cursor_compat_theme(directory, current_theme, search_paths):
    """Supply GTK 3's legacy DND aliases without modifying the user's theme."""
    def find(theme, name, visited=None):
        visited = set() if visited is None else visited
        if theme in visited or not theme or Path(theme).name != theme:
            return None
        visited.add(theme)
        for base in search_paths:
            candidate = base / theme / 'cursors' / name
            if candidate.is_file():
                return candidate.resolve()
        for base in search_paths:
            index = base / theme / 'index.theme'
            if not index.is_file():
                continue
            config = configparser.ConfigParser(interpolation=None)
            try:
                config.read(index)
                inherits = config.get('Icon Theme', 'Inherits', fallback='')
            except configparser.Error:
                continue
            for parent in inherits.replace(';', ',').split(','):
                found = find(parent.strip(), name, visited)
                if found:
                    return found
        return None

    aliases = {'dnd-none': 'no-drop', 'dnd-copy': 'copy', 'dnd-move': 'move',
               'dnd-link': 'alias', 'dnd-ask': 'help'}
    theme_dir = Path(directory) / 'PengoCursorCompat'
    cursors = theme_dir / 'cursors'
    for legacy, modern in aliases.items():
        if find(current_theme, legacy):
            continue
        source = next((found for theme in (current_theme, 'Adwaita', 'default')
                       if (found := find(theme, modern))), None)
        if source:
            cursors.mkdir(parents=True, exist_ok=True)
            (cursors / legacy).symlink_to(source)
    if not cursors.exists():
        return None
    safe_theme = current_theme if current_theme and all(c not in current_theme for c in '\r\n/;') else 'Adwaita'
    (theme_dir / 'index.theme').write_text(f'[Icon Theme]\nName=Pengo cursor compatibility\nInherits={safe_theme}\n')
    return theme_dir.name


def main():
    settings = json.loads(sys.stdin.readline())
    import gi
    gi.require_version('Gtk', '3.0')
    gi.require_version('Gdk', '3.0')
    gi.require_version('GdkPixbuf', '2.0')
    from gi.repository import Gio, GLib

    # GNOME has no layer-shell; ask our existing Shell extension for its bridge.
    native_gnome = False
    if 'gnome' in os.environ.get('XDG_CURRENT_DESKTOP', '').lower() and os.environ.get('WAYLAND_DISPLAY'):
        try:
            bus = Gio.bus_get_sync(Gio.BusType.SESSION, None)
            reply = bus.call_sync('dev.sonux.WinProbe', '/dev/sonux/WinProbe',
                'dev.sonux.WinProbe', 'Call', GLib.Variant('(ss)', ('ShelfVersion', '[]')),
                GLib.VariantType('(s)'), Gio.DBusCallFlags.NO_AUTO_START, 800, None)
            native_gnome = json.loads(reply.unpack()[0]) == 2
        except Exception:
            pass
        os.environ['GDK_BACKEND'] = 'wayland' if native_gnome else 'x11'
    # Xcursor reads its search path when the display opens. Keep this temporary
    # directory alive for the shelf process, and retain all normal search roots.
    cursor_dir = tempfile.TemporaryDirectory(prefix='pengo-cursors-')
    cursor_paths = [Path(p).expanduser() for p in os.environ.get('XCURSOR_PATH', '').split(':') if p]
    cursor_paths += [Path.home() / '.icons', Path.home() / '.local/share/icons',
                     Path('/usr/share/icons'), Path('/usr/share/pixmaps')]
    os.environ['XCURSOR_PATH'] = ':'.join([cursor_dir.name, *(str(p) for p in cursor_paths)])
    from gi.repository import Gtk, Gdk, GdkPixbuf, Pango
    display = Gdk.Display.get_default()
    if display is None:
        raise RuntimeError('No desktop display available for screenshot shelf.')
    gtk_settings = Gtk.Settings.get_default()
    current_cursor_theme = gtk_settings.get_property('gtk-cursor-theme-name') or 'Adwaita'
    compat_theme = cursor_compat_theme(cursor_dir.name, current_cursor_theme, cursor_paths)
    if compat_theme:
        gtk_settings.set_property('gtk-cursor-theme-name', compat_theme)
    layer = None
    if 'wayland' in type(display).__name__.lower() and not native_gnome:
        try:
            gi.require_version('GtkLayerShell', '0.1')
            from gi.repository import GtkLayerShell
            if GtkLayerShell.is_supported():
                layer = GtkLayerShell
        except (ValueError, ImportError):
            pass
        if not layer:
            raise RuntimeError('Screenshot shelf needs GtkLayerShell on this Wayland desktop.')

    lang = settings.get('language', 'auto')
    ar = lang == 'ar' or (lang == 'auto' and os.environ.get('LANG', '').startswith('ar'))
    def tr(en, arabic):
        return arabic if ar else en
    if ar:
        Gtk.Widget.set_default_direction(Gtk.TextDirection.RTL)
    GLib.set_prgname('dev.sonux.PengoShelf')
    application = Gtk.Application(application_id='dev.sonux.PengoShelf', flags=Gio.ApplicationFlags.NON_UNIQUE)
    application.register(None)
    win = Gtk.ApplicationWindow(application=application)
    win.set_title('Pengo Screenshot Shelf')
    win.set_decorated(False)
    win.set_app_paintable(True)
    visual = win.get_screen().get_rgba_visual()
    if visual:
        win.set_visual(visual)
    # Map invisibly until the compositor acknowledges our final placement.
    # Wayland clients cannot position themselves before the first configure.
    Gtk.Widget.set_opacity(win, 0.0)
    # GNOME must be able to configure a different monitor's workarea size.
    win.set_resizable(native_gnome)
    win.set_keep_above(True)
    win.set_skip_taskbar_hint(True)
    win.set_skip_pager_hint(True)
    pointer = display.get_default_seat().get_pointer().get_position()
    monitor = display.get_monitor_at_point(pointer.x, pointer.y) or display.get_monitor(0)
    geo = monitor.get_workarea()
    width, height = min(360, geo.width - 24), min(580, max(240, geo.height - 32))
    target_x, target_y = geo.x + 8, geo.y + (geo.height - height) // 2
    win.set_default_size(width, height)
    if layer:
        layer.init_for_window(win)
        layer.set_namespace(win, 'pengo-shelf')
        layer.set_monitor(win, monitor)
        layer.set_layer(win, layer.Layer.OVERLAY)
        # The surface covers the whole work area and never moves; the shelf is a widget inside it
        # that is placed (and dragged) by GTK. Moving a layer surface by margins lags the pointer
        # by several frames, so a drag chased itself. Input outside the shelf passes through (see
        # `set_input_region`).
        for edge in (layer.Edge.LEFT, layer.Edge.RIGHT, layer.Edge.TOP, layer.Edge.BOTTOM):
            layer.set_anchor(win, edge, True)
            layer.set_margin(win, edge, 0)
        layer.set_exclusive_zone(win, 0)
        layer.set_keyboard_mode(win, layer.KeyboardMode.ON_DEMAND)
    elif not native_gnome:
        win.move(target_x, target_y)

    theme = settings.get('theme', 'dark')
    dark = theme == 'dark' or (theme == 'auto' and Gtk.Settings.get_default().get_property('gtk-application-prefer-dark-theme'))
    bg, fg, muted, card = ('rgba(19,25,37,0.96)', '#edf3ff', '#93a3bc', 'rgba(255,255,255,0.055)') if dark else ('rgba(246,249,255,0.97)', '#172235', '#62738d', 'rgba(40,65,110,0.055)')
    accent = '#85adff' if dark else '#555de6'
    css = Gtk.CssProvider()
    css.load_from_data(('''
      window { background: transparent; color: FG; border: none; }
      box.shelf { background: BG; border: 1px solid alpha(MUTED,0.22); border-radius: 20px;
                  padding: 14px 12px; margin: 10px; box-shadow: 0 6px 10px rgba(0,0,0,0.28); }
      label { color: FG; } label.title { font-size: 17px; font-weight: 500; }
      label.brand { color: ACCENT; font-size: 10px; font-weight: 800; letter-spacing: 2px; }
      label.caption { color: MUTED; font-size: 11px; }
      button { background: CARD; color: FG; border: 1px solid alpha(MUTED,0.12); border-radius: 10px;
               padding: 7px 10px; box-shadow: none; min-height: 18px; }
      button:hover { background: alpha(ACCENT,0.20); border-color: alpha(ACCENT,0.5); }
      button.header-control { padding: 8px; min-width: 16px; min-height: 16px; border-radius: 8px; }
      button.header-control:checked { background: alpha(ACCENT,0.22); border-color: ACCENT; }
      iconview { background: transparent; color: FG; border-radius: 12px; font-size: 10px; }
      iconview:selected { background: alpha(ACCENT,0.32); color: FG; border-radius: 12px; }
      entry { background: CARD; color: FG; border: 1px solid alpha(MUTED,0.12); border-radius: 12px;
              padding: 7px; min-height: 20px; box-shadow: none; font-size: 12px; }
      entry:focus { border-color: alpha(ACCENT,0.55); }
      scrolledwindow { border: none; background: transparent; }
      scrollbar { background: transparent; } scrollbar slider { min-width: 3px; min-height: 32px;
                  background: alpha(MUTED,0.3); border-radius: 6px; border: none; }
      box.transfer { background: alpha(ACCENT,0.09); border: 1px solid alpha(ACCENT,0.18);
                     border-radius: 14px; padding: 12px; }
      label.count { font-size: 12px; font-weight: 600; }
      label.drag-hint { color: ACCENT; font-size: 11px; }
      separator { background: alpha(MUTED,0.13); min-height: 1px; }
    '''.replace('BG', bg).replace('FG', fg).replace('MUTED', muted).replace('CARD', card).replace('ACCENT', accent)).encode())
    Gtk.StyleContext.add_provider_for_screen(win.get_screen(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION)
    box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
    box.get_style_context().add_class('shelf')
    box_pos = [target_x - geo.x, target_y - geo.y]   # where the shelf sits inside the layer surface
    if layer:
        import cairo
        box.set_size_request(width - 20, height - 20)   # the CSS margin (10px) adds the rest
        holder = Gtk.Fixed()
        holder.put(box, box_pos[0], box_pos[1])
        win.add(holder)
        def set_input_region(*_):
            # Everything outside the card must reach the windows below.
            if win.get_window() is None:
                return
            alloc = box.get_allocation()
            if alloc.width <= 1:
                alloc = Gdk.Rectangle()
                alloc.x, alloc.y, alloc.width, alloc.height = box_pos[0] + 10, box_pos[1] + 10, width - 20, height - 20
            win.input_shape_combine_region(cairo.Region(cairo.RectangleInt(alloc.x, alloc.y, alloc.width, alloc.height)))
        box.connect('size-allocate', set_input_region)
        win.connect('realize', set_input_region)
    else:
        win.add(box)
    header = Gtk.Box(spacing=8)
    heading = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=3)
    # One consistent 16px outline icon family, independent of the icon theme.
    paths = {
        'grip': '<path d="M8 5h.01M16 5h.01M8 12h.01M16 12h.01M8 19h.01M16 19h.01" stroke-width="3"/>',
        'close': '<path d="m6 6 12 12M6 18 18 6"/>',
        'locked': '<rect x="5" y="10" width="14" height="11" rx="2"/><path d="M8 10V6a4 4 0 0 1 8 0v4M12 14v3"/>',
        'unlocked': '<rect x="5" y="10" width="14" height="11" rx="2"/><path d="M8 10V6a4 4 0 0 1 8 0M12 14v3"/>',
    }
    def outline_icon(name):
        svg = f'<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="{fg}" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">{paths[name]}</svg>'
        loader = GdkPixbuf.PixbufLoader.new_with_type('svg')
        loader.write(svg.encode()); loader.close()
        return Gtk.Image.new_from_pixbuf(loader.get_pixbuf())
    heading.pack_start(outline_icon('grip'), False, False, 0)
    header.pack_start(heading, True, True, 0)
    close = Gtk.Button()
    close.set_image(outline_icon('close'))
    close.get_style_context().add_class('header-control')
    close.set_valign(Gtk.Align.START)
    close.set_tooltip_text(tr('Close (Esc)', 'إغلاق (Esc)'))
    close.get_accessible().set_name(tr('Close shelf', 'إغلاق الرف'))
    close.connect('clicked', lambda *_: Gtk.main_quit())
    header.pack_end(close, False, False, 0)
    # Only the heading initiates moving; thumbnail drags still export files.
    handle = Gtk.EventBox()
    handle.set_visible_window(False)
    header.remove(heading)
    handle.add(heading)
    header.pack_start(handle, True, True, 0)
    header.reorder_child(handle, 0)
    handle.set_tooltip_text(tr('Drag to move the shelf', 'اسحب لتحريك الرف'))
    pinned = False
    move_origin = None
    def start_move(_widget, event):
        nonlocal move_origin
        if event.button != 1 or pinned:
            return False
        if layer:
            # The surface is fixed, so pointer coordinates are stable: remember where inside the
            # card the pointer grabbed it.
            move_origin = (event.x_root - box_pos[0], event.y_root - box_pos[1])
        else:
            win.begin_move_drag(1, int(event.x_root), int(event.y_root), event.time)
        return True
    def move_shelf(_widget, event):
        if not move_origin:
            return False
        alloc = box.get_allocation()
        x = int(max(0, min(win.get_allocated_width() - alloc.width - 20, event.x_root - move_origin[0])))
        y = int(max(0, min(win.get_allocated_height() - alloc.height - 20, event.y_root - move_origin[1])))
        if (x, y) != tuple(box_pos):
            box_pos[0], box_pos[1] = x, y
            holder.move(box, x, y)
            set_input_region()
        return True
    def end_move(*_):
        nonlocal move_origin
        move_origin = None
        return False
    handle.add_events(Gdk.EventMask.BUTTON_PRESS_MASK | Gdk.EventMask.BUTTON_RELEASE_MASK | Gdk.EventMask.POINTER_MOTION_MASK)
    handle.connect('button-press-event', start_move)
    handle.connect('motion-notify-event', move_shelf)
    handle.connect('button-release-event', end_move)
    pin = Gtk.ToggleButton()
    pin.set_image(outline_icon('unlocked'))
    pin.get_style_context().add_class('header-control')
    pin.set_valign(Gtk.Align.START)
    pin.set_tooltip_text(tr('Lock shelf position', 'تثبيت موضع الرف'))
    pin.get_accessible().set_name(tr('Lock shelf position', 'تثبيت موضع الرف'))
    def toggle_pin(button):
        nonlocal pinned
        pinned = button.get_active()
        button.set_image(outline_icon('locked' if pinned else 'unlocked'))
        button.get_accessible().set_name(tr('Unlock shelf position', 'إلغاء تثبيت موضع الرف') if pinned else tr('Lock shelf position', 'تثبيت موضع الرف'))
        button.set_tooltip_text(tr('Unlock shelf position', 'إلغاء تثبيت موضع الرف') if pinned else tr('Lock shelf position', 'تثبيت موضع الرف'))
    pin.connect('toggled', toggle_pin)
    header.pack_end(pin, False, False, 0)
    box.pack_start(header, False, False, 0)
    search = Gtk.SearchEntry(placeholder_text=tr('Search screenshots…', 'ابحث عن لقطة…'))
    box.pack_start(search, False, False, 0)
    model = Gtk.ListStore(GdkPixbuf.Pixbuf, str, str)
    filtered = model.filter_new()
    filtered.set_visible_func(lambda m, it, _: search.get_text().casefold() in m[it][1].casefold())
    view = Gtk.IconView.new_with_model(filtered)
    view.set_selection_mode(Gtk.SelectionMode.MULTIPLE)
    view.set_pixbuf_column(0)
    text_cell = Gtk.CellRendererText()
    text_cell.set_fixed_size(132, 30)
    text_cell.set_property('ellipsize', Pango.EllipsizeMode.MIDDLE)
    text_cell.set_property('alignment', Pango.Alignment.CENTER)
    text_cell.set_property('xalign', 0.5)
    view.pack_start(text_cell, False)
    view.add_attribute(text_cell, 'text', 1)
    view.set_tooltip_column(1)
    view.set_columns(2)
    view.set_item_width(132)
    view.set_margin(0)
    view.set_item_padding(5)
    view.set_row_spacing(12)
    view.set_column_spacing(6)
    scroll = Gtk.ScrolledWindow()
    scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC)
    scroll.add(view)
    box.pack_start(scroll, True, True, 0)
    empty = Gtk.Label(label=tr('No screenshots yet. Take a capture to get started.', 'لا توجد صور بعد. التقط صورة لتظهر هنا.'))
    empty.set_line_wrap(True)
    empty.set_max_width_chars(28)
    box.pack_start(empty, False, False, 0)
    status = Gtk.Label(xalign=0)
    status.get_style_context().add_class('count')
    box.pack_start(status, False, False, 0)
    actions = Gtk.Box(spacing=8)
    for en, arabic, callback in [('Select all', 'تحديد الكل', view.select_all), ('Clear', 'إلغاء التحديد', view.unselect_all)]:
        button = Gtk.Button(label=tr(en, arabic))
        button.connect('clicked', lambda _, fn=callback: fn())
        actions.pack_start(button, True, True, 0)
    box.pack_start(actions, False, False, 0)
    def selected():
        return [filtered[p][2] for p in sorted(view.get_selected_items(), key=lambda p: p.get_indices())]
    def update_status(*_):
        count = len(view.get_selected_items())
        status.set_text(tr(f'{count} selected' if count else f'{len(filtered)} screenshots',
                           f'{count} محددة' if count else f'{len(filtered)} لقطة'))
        empty.set_visible(len(filtered) == 0)
        empty.set_text(tr('No matching screenshots' if search.get_text() else 'No screenshots yet. Take a capture to get started.',
                          'لا توجد صور مطابقة' if search.get_text() else 'لا توجد صور بعد. التقط صورة لتظهر هنا.'))
    view.connect('selection-changed', update_status)
    search.connect('search-changed', lambda *_: (filtered.refilter(), update_status()))
    dragging = False
    drag_files = []
    # Use GTK's URI target family, including FileTransfer portal targets. A bare
    # text/uri-list exposes host paths that sandboxed browsers cannot read.
    view.drag_source_set(Gdk.ModifierType.BUTTON1_MASK, [], Gdk.DragAction.COPY)
    view.drag_source_add_uri_targets()
    pressed_path = None
    deferred_click = False
    press_selection = []
    def button_press(_view, event):
        nonlocal pressed_path, deferred_click, press_selection
        if event.button != 1:
            return False
        pressed_path = view.get_path_at_pos(int(event.x), int(event.y))
        press_selection = selected()
        modified = event.state & (Gdk.ModifierType.CONTROL_MASK | Gdk.ModifierType.SHIFT_MASK)
        deferred_click = bool(pressed_path is not None and view.path_is_selected(pressed_path) and not modified)
        # GTK collapses a multiple selection on press; defer that until release
        # so a drag of any selected thumbnail carries the entire selection.
        if deferred_click:
            view.grab_focus()
            return True
        return False
    def button_release(_view, event):
        nonlocal deferred_click
        if event.button == 1 and deferred_click and not dragging and pressed_path is not None:
            view.unselect_all()
            view.select_path(pressed_path)
        deferred_click = False
        return False
    view.connect('button-press-event', button_press)
    view.connect('button-release-event', button_release)
    def drag_begin(_view, context):
        nonlocal dragging, drag_files
        dragging = True
        drag_files = press_selection if deferred_click else selected()
        if not drag_files and pressed_path is not None:
            drag_files = [filtered[pressed_path][2]]
        if drag_files:
            Gtk.drag_set_icon_name(context, 'image-x-generic', 0, 0)
    def drag_data(_view, _context, data, _info, _time):
        uris = [Path(p).as_uri() for p in drag_files if Path(p).is_file()]
        if not uris or not data.set_uris(uris):
            print('Screenshot transfer failed: the selected files are unavailable or the desktop file portal could not export them.', file=sys.stderr, flush=True)
    def drag_end(*_):
        nonlocal dragging, deferred_click
        dragging = False
        deferred_click = False
    view.connect('drag-begin', drag_begin)
    view.connect_after('drag-data-get', drag_data)
    view.connect('drag-end', drag_end)
    def key(_win, event):
        if event.keyval == Gdk.KEY_Escape:
            Gtk.main_quit()
            return True
        if event.state & Gdk.ModifierType.CONTROL_MASK and event.keyval in (Gdk.KEY_a, Gdk.KEY_A) and not search.has_focus():
            view.select_all()
            return True
        return False
    win.connect('key-press-event', key)
    win.connect('destroy', lambda *_: Gtk.main_quit())

    # Scan and decode away from GTK's thread. Retain selection and thumbnails on refresh.
    root = Path(settings['output_dir']).expanduser().absolute()
    cache = {}
    last = None
    loading = False
    def apply(rows, signature):
        nonlocal last, loading
        if dragging:
            loading = False
            return False
        keep = set(selected())
        model.clear()
        for pixbuf, name, path in rows:
            model.append([pixbuf, name, path])
        for row in filtered:
            if row[2] in keep:
                view.select_path(row.path)
        last = signature
        loading = False
        update_status()
        return False
    def scan():
        nonlocal loading
        if loading or dragging:
            return True
        loading = True
        def work():
            try:
                files = []
                if root.is_dir():
                    for p in root.iterdir():
                        try:
                            if p.is_file() and p.suffix.lower() in ('.png', '.jpg', '.jpeg', '.webp', '.bmp'):
                                st = p.stat()
                                if st.st_size > 0:
                                    files.append((str(p), st.st_mtime_ns, st.st_size))
                        except OSError:
                            continue
                files.sort(key=lambda f: (-f[1], f[0]))
                signature = tuple(files)
                if signature == last:
                    GLib.idle_add(done)
                    return
                rows = []
                fresh = {}
                for item in files:
                    pixbuf = cache.get(item)
                    if pixbuf is None:
                        try:
                            pixbuf = GdkPixbuf.Pixbuf.new_from_file_at_scale(item[0], 128, 96, True)
                        except GLib.Error:
                            # Keep unreadable/partially written files visible and draggable.
                            pixbuf = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, True, 8, 128, 96)
                            pixbuf.fill(0x28344aff)
                    fresh[item] = pixbuf
                    rows.append((pixbuf, Path(item[0]).name, item[0]))
                cache.clear()
                cache.update(fresh)
                GLib.idle_add(apply, rows, signature)
            except OSError as error:
                print(f'Cannot read screenshot folder: {error}', file=sys.stderr, flush=True)
                GLib.idle_add(done)
        threading.Thread(target=work, daemon=True).start()
        return True
    def done():
        nonlocal loading
        loading = False
        return False
    def watch_parent():
        # Reading stdin in a thread avoids a buffered readline / GLib fd-watch race.
        for _ in sys.stdin:
            pass
        GLib.idle_add(Gtk.main_quit)
    threading.Thread(target=watch_parent, daemon=True).start()
    win.show_all()
    placed_samples = 0
    placement_deadline = GLib.get_monotonic_time() + 5_000_000
    def reveal_when_placed():
        nonlocal placed_samples
        if native_gnome:
            try:
                reply = bus.call_sync('dev.sonux.WinProbe', '/dev/sonux/WinProbe',
                    'dev.sonux.WinProbe', 'Call', GLib.Variant('(ss)', ('ShelfPlaced', '[]')),
                    GLib.VariantType('(s)'), Gio.DBusCallFlags.NO_AUTO_START, 300, None)
                placed = json.loads(reply.unpack()[0]) is True
            except GLib.Error:
                placed = False
        elif layer:
            placed = win.get_mapped()
        else:
            pos = win.get_position()
            placed = abs(pos.root_x - target_x) <= 2 and abs(pos.root_y - target_y) <= 2
            if not placed:
                win.move(target_x, target_y)
        placed_samples = placed_samples + 1 if placed else 0
        if placed_samples < 2:
            if GLib.get_monotonic_time() >= placement_deadline:
                print('Screenshot shelf could not confirm its position. Update the Pengo GNOME extension and reopen the shelf.', file=sys.stderr, flush=True)
                Gtk.main_quit()
                return False
            return True
        if Gtk.Settings.get_default().get_property('gtk-enable-animations'):
            started = GLib.get_monotonic_time()
            def fade_in():
                progress = min(1.0, (GLib.get_monotonic_time() - started) / 180_000)
                Gtk.Widget.set_opacity(win, 1 - (1 - progress) ** 3)
                return progress < 1
            GLib.timeout_add(16, fade_in)
        else:
            Gtk.Widget.set_opacity(win, 1.0)
        return False
    GLib.timeout_add(40, reveal_when_placed)
    view.grab_focus()
    update_status()
    scan()
    GLib.timeout_add_seconds(2, scan)
    print('ready: ' + ('gnome' if native_gnome else 'layer-shell' if layer else 'x11'), flush=True)
    Gtk.main()


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        print(f'Screenshot shelf: {error}. Requires Python 3, PyGObject and GTK 3 (plus GtkLayerShell on other Wayland desktops).', file=sys.stderr, flush=True)
        sys.exit(1)
