//! Wayland desktops other than GNOME (KDE, Sway, Hyprland, river, niri, COSMIC, ...).
//!
//! Everything here talks to the compositor through standard protocols, never through
//! per-desktop tools:
//!  * outputs: `wl_output` + `xdg-output` (logical position and size),
//!  * frozen frame: `ext-image-copy-capture-v1`, then `wlr-screencopy-v1`, then the
//!    `org.freedesktop.portal.Screenshot` portal (the only route KWin offers),
//!  * layer shell availability is probed from the registry.
//!
//! The module has no dependency on the rest of the application so it can be tested alone.

use image::RgbaImage;
use serde::Serialize;
use std::os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};
use wayland_client::{
    delegate_noop,
    globals::{registry_queue_init, GlobalList, GlobalListContents},
    protocol::{
        wl_buffer::WlBuffer,
        wl_output::{self, WlOutput},
        wl_registry::WlRegistry,
        wl_shm::{self, WlShm},
        wl_shm_pool::WlShmPool,
    },
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum,
};
use wayland_protocols::ext::image_capture_source::v1::client::{
    ext_image_capture_source_v1::ExtImageCaptureSourceV1,
    ext_output_image_capture_source_manager_v1::ExtOutputImageCaptureSourceManagerV1,
};
use wayland_protocols::ext::image_copy_capture::v1::client::{
    ext_image_copy_capture_frame_v1::{self, ExtImageCopyCaptureFrameV1},
    ext_image_copy_capture_manager_v1::{ExtImageCopyCaptureManagerV1, Options as ExtOptions},
    ext_image_copy_capture_session_v1::{self, ExtImageCopyCaptureSessionV1},
};
use wayland_protocols::xdg::xdg_output::zv1::client::{
    zxdg_output_manager_v1::ZxdgOutputManagerV1,
    zxdg_output_v1::{self, ZxdgOutputV1},
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

/// One monitor, in compositor (logical) coordinates.
#[derive(Serialize, Clone, Debug, Default, PartialEq)]
pub struct Output {
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The frozen pixels of one output.
pub struct Shot {
    pub output: Output,
    pub img: RgbaImage,
}

impl Shot {
    /// Image pixels per logical pixel.
    pub fn scale(&self) -> f64 {
        self.img.width() as f64 / self.output.w.max(1) as f64
    }
}

/// What the compositor offers.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Caps {
    pub layer_shell: bool,
    pub ext_capture: bool,
    pub wlr_screencopy: bool,
}

// ------------------------------------------------------------------ state

#[derive(Default)]
struct OutState {
    wl: Option<WlOutput>,
    name: String,
    mode: (i32, i32),
    pos: (i32, i32),
    transform: u32,
    lpos: Option<(i32, i32)>,
    lsize: Option<(i32, i32)>,
    xdg_name: String,
}

#[derive(Default)]
struct Job {
    format: Option<wl_shm::Format>,
    size: (u32, u32),
    stride: u32,
    buffer: Option<WlBuffer>,
    map: Option<MemMap>,
    y_invert: bool,
    finished: Option<Result<(), String>>,
    // ext-image-copy-capture
    session: Option<ExtImageCopyCaptureSessionV1>,
    frame_ext: Option<ExtImageCopyCaptureFrameV1>,
    frame_wlr: Option<ZwlrScreencopyFrameV1>,
    transform: u32,
}

#[derive(Default)]
struct State {
    outputs: Vec<OutState>,
    jobs: Vec<Job>,
    shm: Option<WlShm>,
}

struct MemMap {
    ptr: *mut u8,
    len: usize,
    _fd: OwnedFd,
}

impl MemMap {
    fn new(len: usize) -> Result<MemMap, String> {
        unsafe {
            let fd = libc::memfd_create(c"pengo-shot".as_ptr(), libc::MFD_CLOEXEC);
            if fd < 0 {
                return Err(format!("memfd_create failed: {}", std::io::Error::last_os_error()));
            }
            let fd = OwnedFd::from_raw_fd(fd);
            if libc::ftruncate(fd.as_raw_fd(), len as libc::off_t) != 0 {
                return Err(format!("ftruncate failed: {}", std::io::Error::last_os_error()));
            }
            let ptr = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            );
            if ptr == libc::MAP_FAILED {
                return Err(format!("mmap failed: {}", std::io::Error::last_os_error()));
            }
            Ok(MemMap { ptr: ptr as *mut u8, len, _fd: fd })
        }
    }
    fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
}

impl Drop for MemMap {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.ptr as *mut _, self.len) };
    }
}

// SAFETY: the mapping is private to this module and only touched from the capture thread.
unsafe impl Send for MemMap {}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(_: &mut Self, _: &WlRegistry, _: <WlRegistry as Proxy>::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<WlOutput, usize> for State {
    fn event(state: &mut Self, _: &WlOutput, event: wl_output::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some(o) = state.outputs.get_mut(*idx) else { return };
        match event {
            wl_output::Event::Geometry { x, y, transform, .. } => {
                o.pos = (x, y);
                o.transform = match transform {
                    WEnum::Value(t) => t as u32,
                    WEnum::Unknown(v) => v,
                };
            }
            wl_output::Event::Mode { flags, width, height, .. } => {
                let current = matches!(flags, WEnum::Value(f) if f.contains(wl_output::Mode::Current));
                if current || o.mode == (0, 0) {
                    o.mode = (width, height);
                }
            }
            wl_output::Event::Name { name } => o.name = name,
            _ => {}
        }
    }
}

impl Dispatch<ZxdgOutputV1, usize> for State {
    fn event(state: &mut Self, _: &ZxdgOutputV1, event: zxdg_output_v1::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let Some(o) = state.outputs.get_mut(*idx) else { return };
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => o.lpos = Some((x, y)),
            zxdg_output_v1::Event::LogicalSize { width, height } => o.lsize = Some((width, height)),
            zxdg_output_v1::Event::Name { name } => o.xdg_name = name,
            _ => {}
        }
    }
}

delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlShmPool);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ZxdgOutputManagerV1);
delegate_noop!(State: ZwlrScreencopyManagerV1);
delegate_noop!(State: ExtImageCopyCaptureManagerV1);
delegate_noop!(State: ExtOutputImageCaptureSourceManagerV1);
delegate_noop!(State: ignore ExtImageCaptureSourceV1);

// ---- wlr-screencopy frame

impl Dispatch<ZwlrScreencopyFrameV1, usize> for State {
    fn event(state: &mut Self, frame: &ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, idx: &usize, _: &Connection, qh: &QueueHandle<Self>) {
        use zwlr_screencopy_frame_v1::Event as E;
        match event {
            E::Buffer { format, width, height, stride } => {
                let job = &mut state.jobs[*idx];
                // Keep the first shm offer; a later one only repeats it in another format.
                if job.format.is_none() {
                    job.format = match format {
                        WEnum::Value(f) => Some(f),
                        WEnum::Unknown(_) => None,
                    };
                    job.size = (width, height);
                    job.stride = stride;
                }
                // Version 1-2 compositors send no BufferDone: copy right away.
                if frame.version() < 3 {
                    start_wlr_copy(state, *idx, frame, qh);
                }
            }
            E::BufferDone => start_wlr_copy(state, *idx, frame, qh),
            E::Flags { flags } => {
                state.jobs[*idx].y_invert = matches!(flags, WEnum::Value(f) if f.contains(zwlr_screencopy_frame_v1::Flags::YInvert));
            }
            E::Ready { .. } => state.jobs[*idx].finished = Some(Ok(())),
            E::Failed => state.jobs[*idx].finished = Some(Err("the compositor refused to copy the output".into())),
            _ => {}
        }
    }
}

fn start_wlr_copy(state: &mut State, idx: usize, frame: &ZwlrScreencopyFrameV1, qh: &QueueHandle<State>) {
    if state.jobs[idx].buffer.is_some() {
        return;
    }
    match make_buffer(state, idx, qh) {
        Ok(buf) => {
            frame.copy(&buf);
            state.jobs[idx].buffer = Some(buf);
        }
        Err(e) => state.jobs[idx].finished = Some(Err(e)),
    }
}

// ---- ext-image-copy-capture session + frame

impl Dispatch<ExtImageCopyCaptureSessionV1, usize> for State {
    fn event(state: &mut Self, session: &ExtImageCopyCaptureSessionV1, event: ext_image_copy_capture_session_v1::Event, idx: &usize, _: &Connection, qh: &QueueHandle<Self>) {
        use ext_image_copy_capture_session_v1::Event as E;
        match event {
            E::BufferSize { width, height } => state.jobs[*idx].size = (width, height),
            E::ShmFormat { format } => {
                let job = &mut state.jobs[*idx];
                if let WEnum::Value(f) = format {
                    // Prefer the formats we can convert without surprises.
                    let rank = |f: wl_shm::Format| match f {
                        wl_shm::Format::Xrgb8888 => 0,
                        wl_shm::Format::Argb8888 => 1,
                        wl_shm::Format::Xbgr8888 => 2,
                        wl_shm::Format::Abgr8888 => 3,
                        _ => 9,
                    };
                    if rank(f) < 9 && job.format.map_or(true, |cur| rank(f) < rank(cur)) {
                        job.format = Some(f);
                    }
                }
            }
            E::Done => {
                if state.jobs[*idx].buffer.is_some() {
                    return;
                }
                let job = &mut state.jobs[*idx];
                job.stride = job.size.0 * 4;
                match make_buffer(state, *idx, qh) {
                    Ok(buf) => {
                        let frame = session.create_frame(qh, *idx);
                        frame.attach_buffer(&buf);
                        frame.damage_buffer(0, 0, state.jobs[*idx].size.0 as i32, state.jobs[*idx].size.1 as i32);
                        frame.capture();
                        state.jobs[*idx].buffer = Some(buf);
                        state.jobs[*idx].frame_ext = Some(frame);
                    }
                    Err(e) => state.jobs[*idx].finished = Some(Err(e)),
                }
            }
            E::Stopped => {
                if state.jobs[*idx].finished.is_none() {
                    state.jobs[*idx].finished = Some(Err("the capture session was stopped".into()));
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<ExtImageCopyCaptureFrameV1, usize> for State {
    fn event(state: &mut Self, _: &ExtImageCopyCaptureFrameV1, event: ext_image_copy_capture_frame_v1::Event, idx: &usize, _: &Connection, _: &QueueHandle<Self>) {
        use ext_image_copy_capture_frame_v1::Event as E;
        match event {
            E::Transform { transform } => {
                state.jobs[*idx].transform = match transform {
                    WEnum::Value(t) => t as u32,
                    WEnum::Unknown(v) => v,
                };
            }
            E::Ready => state.jobs[*idx].finished = Some(Ok(())),
            E::Failed { reason } => {
                state.jobs[*idx].finished = Some(Err(format!("the compositor could not capture the output ({reason:?})")));
            }
            _ => {}
        }
    }
}

fn make_buffer(state: &mut State, idx: usize, qh: &QueueHandle<State>) -> Result<WlBuffer, String> {
    let shm = state.shm.clone().ok_or("the compositor has no wl_shm")?;
    let job = &mut state.jobs[idx];
    let format = job.format.ok_or("the compositor offered no shared-memory pixel format")?;
    if job.size.0 == 0 || job.size.1 == 0 || job.stride == 0 {
        return Err("the compositor reported an empty buffer size".into());
    }
    let len = job.stride as usize * job.size.1 as usize;
    let map = MemMap::new(len)?;
    let pool = shm.create_pool(map._fd.as_fd(), len as i32, qh, ());
    let buf = pool.create_buffer(0, job.size.0 as i32, job.size.1 as i32, job.stride as i32, format, qh, ());
    pool.destroy();
    job.map = Some(map);
    Ok(buf)
}

// ------------------------------------------------------------- connection

struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    qh: QueueHandle<State>,
    globals: GlobalList,
    state: State,
}

fn has(globals: &GlobalList, interface: &str) -> bool {
    globals.contents().with_list(|l| l.iter().any(|g| g.interface == interface))
}

fn connect() -> Result<Session, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("cannot connect to the Wayland display: {e}"))?;
    let (globals, queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
    let qh = queue.handle();
    Ok(Session { conn, queue, qh, globals, state: State::default() })
}

/// Which protocols the running compositor offers.
pub fn caps() -> Option<Caps> {
    let s = connect().ok()?;
    Some(Caps {
        layer_shell: has(&s.globals, "zwlr_layer_shell_v1"),
        ext_capture: has(&s.globals, "ext_image_copy_capture_manager_v1")
            && has(&s.globals, "ext_output_image_capture_source_manager_v1"),
        wlr_screencopy: has(&s.globals, "zwlr_screencopy_manager_v1"),
    })
}

/// Reads and dispatches events for at most `slice`, so a silent compositor can't hang us.
fn pump(s: &mut Session, slice: Duration) -> Result<(), String> {
    s.queue.dispatch_pending(&mut s.state).map_err(|e| e.to_string())?;
    s.conn.flush().map_err(|e| e.to_string())?;
    if let Some(guard) = s.conn.prepare_read() {
        let mut pfd = libc::pollfd { fd: guard.connection_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
        let ready = unsafe { libc::poll(&mut pfd, 1, slice.as_millis() as i32) };
        if ready > 0 {
            guard.read().map_err(|e| e.to_string())?;
        } else {
            drop(guard);
        }
    }
    s.queue.dispatch_pending(&mut s.state).map_err(|e| e.to_string())?;
    Ok(())
}

fn roundtrip(s: &mut Session) -> Result<(), String> {
    s.queue.roundtrip(&mut s.state).map(|_| ()).map_err(|e| e.to_string())
}

/// Binds every `wl_output` (plus its xdg-output twin) and waits until their data arrived.
fn discover_outputs(s: &mut Session) -> Result<(), String> {
    s.state.shm = s.globals.bind::<WlShm, _, _>(&s.qh, 1..=1, ()).ok();
    let xdg = s.globals.bind::<ZxdgOutputManagerV1, _, _>(&s.qh, 1..=3, ()).ok();
    let list: Vec<(u32, u32)> = s.globals.contents().with_list(|l| {
        l.iter().filter(|g| g.interface == "wl_output").map(|g| (g.name, g.version)).collect()
    });
    if list.is_empty() {
        return Err("the compositor reports no outputs".into());
    }
    for (i, (name, version)) in list.into_iter().enumerate() {
        let wl: WlOutput = s.globals.registry().bind(name, version.min(4), &s.qh, i);
        if let Some(m) = &xdg {
            m.get_xdg_output(&wl, &s.qh, i);
        }
        s.state.outputs.push(OutState { wl: Some(wl), ..Default::default() });
    }
    roundtrip(s)?;
    roundtrip(s)?;
    Ok(())
}

fn outputs_of(state: &State) -> Vec<Output> {
    state
        .outputs
        .iter()
        .map(|o| {
            let name = if !o.name.is_empty() { o.name.clone() } else { o.xdg_name.clone() };
            // Without xdg-output, fall back to the wl_output mode (right for unscaled screens).
            let swap = matches!(o.transform, 1 | 3 | 5 | 7);
            let mode = if swap { (o.mode.1, o.mode.0) } else { o.mode };
            let (x, y) = o.lpos.unwrap_or(o.pos);
            let (w, h) = o.lsize.unwrap_or(mode);
            Output { name, x, y, w, h }
        })
        .collect()
}

/// Logical layout of all outputs (no capture).
pub fn outputs() -> Result<Vec<Output>, String> {
    let mut s = connect()?;
    discover_outputs(&mut s)?;
    Ok(outputs_of(&s.state))
}

// ---------------------------------------------------------------- capture

/// Frozen frames of every output. The first working route wins:
/// `ext-image-copy-capture` -> `wlr-screencopy` -> the Screenshot portal -> Spectacle.
/// Which route produced the last frame, and why the faster ones were skipped (for the log).
pub fn last_route() -> String {
    LAST_ROUTE.lock().map(|r| r.clone()).unwrap_or_default()
}

static LAST_ROUTE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn route(name: &str, errors: &[String]) {
    if let Ok(mut r) = LAST_ROUTE.lock() {
        *r = if errors.is_empty() { name.to_string() } else { format!("{name} (after: {})", errors.join("; ")) };
    }
}

/// Plasma only: KWin leaves the caller's own windows out of its screenshots, so Pengo's main
/// window needs no hiding (and no wait for the compositor to unmap it). `None` when KWin's
/// interface is not available; the caller then hides its windows and uses `grab_all`.
pub fn grab_kwin() -> Option<Vec<Shot>> {
    if !std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_ascii_lowercase().contains("kde")) {
        return None;
    }
    let mut s = connect().ok()?;
    discover_outputs(&mut s).ok()?;
    let outs = outputs_of(&s.state);
    let full = kwin_screenshot().ok()?;
    route("kwin", &[]);
    Some(split_workspace(outs, full))
}

pub fn grab_all() -> Result<Vec<Shot>, String> {
    let mut s = connect()?;
    discover_outputs(&mut s)?;
    let outs = outputs_of(&s.state);
    let mut errors: Vec<String> = Vec::new();

    if has(&s.globals, "ext_image_copy_capture_manager_v1") && has(&s.globals, "ext_output_image_capture_source_manager_v1") {
        match grab_protocol(&mut s, true) {
            Ok(images) => {
                route("ext-image-copy-capture", &errors);
                return Ok(pair(outs, images));
            }
            Err(e) => errors.push(format!("ext-image-copy-capture: {e}")),
        }
    }
    if has(&s.globals, "zwlr_screencopy_manager_v1") {
        match grab_protocol(&mut s, false) {
            Ok(images) => {
                route("wlr-screencopy", &errors);
                return Ok(pair(outs, images));
            }
            Err(e) => errors.push(format!("wlr-screencopy: {e}")),
        }
    }
    // KWin offers neither protocol, and the portal asks for permission the first time (a long
    // wait with no visible reason), so Spectacle - always installed with Plasma - goes first there.
    let kde = std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|d| d.to_ascii_lowercase().contains("kde"));
    if kde {
        match kwin_screenshot() {
            Ok(full) => {
                route("kwin", &errors);
                return Ok(split_workspace(outs, full));
            }
            Err(e) => errors.push(format!("kwin: {e}")),
        }
        match spectacle_screenshot() {
            Ok(full) => {
                route("spectacle", &errors);
                return Ok(split_workspace(outs, full));
            }
            Err(e) => errors.push(format!("spectacle: {e}")),
        }
    }
    match portal_screenshot() {
        Ok(full) => {
            route("portal", &errors);
            return Ok(split_workspace(outs, full));
        }
        Err(e) => errors.push(format!("screenshot portal: {e}")),
    }
    if !kde {
        if let Ok(full) = spectacle_screenshot() {
            route("spectacle", &errors);
            return Ok(split_workspace(outs, full));
        }
    }
    Err(format!("no way to capture the screen worked ({})", errors.join("; ")))
}

fn pair(outs: Vec<Output>, images: Vec<RgbaImage>) -> Vec<Shot> {
    outs.into_iter().zip(images).map(|(output, img)| Shot { output, img }).collect()
}

fn grab_protocol(s: &mut Session, ext: bool) -> Result<Vec<RgbaImage>, String> {
    s.state.jobs.clear();
    let count = s.state.outputs.len();
    let wlr = if ext { None } else { Some(s.globals.bind::<ZwlrScreencopyManagerV1, _, _>(&s.qh, 1..=3, ()).map_err(|e| e.to_string())?) };
    let (copy, source) = if ext {
        (
            Some(s.globals.bind::<ExtImageCopyCaptureManagerV1, _, _>(&s.qh, 1..=1, ()).map_err(|e| e.to_string())?),
            Some(s.globals.bind::<ExtOutputImageCaptureSourceManagerV1, _, _>(&s.qh, 1..=1, ()).map_err(|e| e.to_string())?),
        )
    } else {
        (None, None)
    };
    for i in 0..count {
        s.state.jobs.push(Job::default());
        let output = s.state.outputs[i].wl.clone().ok_or("missing output")?;
        if let Some(wlr) = &wlr {
            let frame = wlr.capture_output(0, &output, &s.qh, i);
            s.state.jobs[i].frame_wlr = Some(frame);
        } else if let (Some(copy), Some(source)) = (&copy, &source) {
            let src = source.create_source(&output, &s.qh, ());
            let session = copy.create_session(&src, ExtOptions::empty(), &s.qh, i);
            s.state.jobs[i].session = Some(session);
        }
    }
    let deadline = Instant::now() + Duration::from_secs(4);
    while s.state.jobs.iter().any(|j| j.finished.is_none()) {
        if Instant::now() > deadline {
            return Err("timed out waiting for the compositor".into());
        }
        pump(s, Duration::from_millis(100))?;
    }
    let mut images = Vec::with_capacity(count);
    for i in 0..count {
        let job = &s.state.jobs[i];
        if let Some(Err(e)) = &job.finished {
            return Err(e.clone());
        }
        let img = convert(job)?;
        images.push(apply_transform(img, s.state.outputs[i].transform));
    }
    for job in &s.state.jobs {
        if let Some(b) = &job.buffer { b.destroy(); }
        if let Some(f) = &job.frame_wlr { f.destroy(); }
        if let Some(f) = &job.frame_ext { f.destroy(); }
        if let Some(x) = &job.session { x.destroy(); }
    }
    let _ = s.conn.flush();
    Ok(images)
}

/// Shared-memory pixels -> RGBA8 (little-endian formats only, as every compositor offers).
fn convert(job: &Job) -> Result<RgbaImage, String> {
    let map = job.map.as_ref().ok_or("no pixel data")?;
    let (w, h, stride) = (job.size.0 as usize, job.size.1 as usize, job.stride as usize);
    let src = map.bytes();
    let format = job.format.ok_or("no pixel format")?;
    let mut out = vec![255u8; w * h * 4];
    for y in 0..h {
        let sy = if job.y_invert { h - 1 - y } else { y };
        let row = &src[sy * stride..sy * stride + w * 4];
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        for (d, s) in dst.chunks_exact_mut(4).zip(row.chunks_exact(4)) {
            match format {
                wl_shm::Format::Argb8888 | wl_shm::Format::Xrgb8888 => {
                    d[0] = s[2]; d[1] = s[1]; d[2] = s[0];
                }
                wl_shm::Format::Abgr8888 | wl_shm::Format::Xbgr8888 => {
                    d[0] = s[0]; d[1] = s[1]; d[2] = s[2];
                }
                wl_shm::Format::Xrgb2101010 | wl_shm::Format::Argb2101010 => {
                    let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                    d[0] = (((v >> 20) & 0x3ff) >> 2) as u8;
                    d[1] = (((v >> 10) & 0x3ff) >> 2) as u8;
                    d[2] = ((v & 0x3ff) >> 2) as u8;
                }
                wl_shm::Format::Xbgr2101010 | wl_shm::Format::Abgr2101010 => {
                    let v = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
                    d[0] = ((v & 0x3ff) >> 2) as u8;
                    d[1] = (((v >> 10) & 0x3ff) >> 2) as u8;
                    d[2] = (((v >> 20) & 0x3ff) >> 2) as u8;
                }
                other => return Err(format!("unsupported pixel format {other:?}")),
            }
        }
    }
    RgbaImage::from_raw(w as u32, h as u32, out).ok_or_else(|| "bad image buffer".to_string())
}

/// Buffers arrive in the panel's native orientation; undo `wl_output.transform`.
fn apply_transform(img: RgbaImage, transform: u32) -> RgbaImage {
    use image::imageops::{flip_horizontal, rotate180, rotate270, rotate90};
    match transform {
        1 => rotate90(&img),
        2 => rotate180(&img),
        3 => rotate270(&img),
        4 => flip_horizontal(&img),
        5 => flip_horizontal(&rotate90(&img)),
        6 => flip_horizontal(&rotate180(&img)),
        7 => flip_horizontal(&rotate270(&img)),
        _ => img,
    }
}

// ------------------------------------------------- whole-desktop fallbacks

/// Cuts a whole-workspace picture (portal / Spectacle) into one picture per output.
fn split_workspace(outs: Vec<Output>, full: RgbaImage) -> Vec<Shot> {
    let usable: Vec<&Output> = outs.iter().filter(|o| o.w > 0 && o.h > 0).collect();
    if usable.is_empty() {
        let output = Output { name: "screen".into(), x: 0, y: 0, w: full.width() as i32, h: full.height() as i32 };
        return vec![Shot { output, img: full }];
    }
    let min_x = usable.iter().map(|o| o.x).min().unwrap_or(0);
    let min_y = usable.iter().map(|o| o.y).min().unwrap_or(0);
    let max_x = usable.iter().map(|o| o.x + o.w).max().unwrap_or(1);
    let max_y = usable.iter().map(|o| o.y + o.h).max().unwrap_or(1);
    let (rx, ry) = (
        full.width() as f64 / (max_x - min_x).max(1) as f64,
        full.height() as f64 / (max_y - min_y).max(1) as f64,
    );
    outs.into_iter()
        .filter(|o| o.w > 0 && o.h > 0)
        .filter_map(|o| {
            let x = (((o.x - min_x) as f64 * rx).round() as u32).min(full.width().saturating_sub(1));
            let y = (((o.y - min_y) as f64 * ry).round() as u32).min(full.height().saturating_sub(1));
            let w = ((o.w as f64 * rx).round() as u32).min(full.width() - x);
            let h = ((o.h as f64 * ry).round() as u32).min(full.height() - y);
            (w > 0 && h > 0).then(|| Shot {
                img: image::imageops::crop_imm(&full, x, y, w, h).to_image(),
                output: o,
            })
        })
        .collect()
}

/// `org.freedesktop.portal.Screenshot` (non-interactive). KDE and COSMIC implement it;
/// the first call may show the desktop's own permission prompt.
fn portal_screenshot() -> Result<RgbaImage, String> {
    use zbus::blocking::Connection as Bus;
    use zbus::zvariant::Value;

    let bus = Bus::session().map_err(|e| e.to_string())?;
    // The user may need to answer a permission prompt the first time.
    let result = crate::portal::request(&bus, Duration::from_secs(45), |token| {
        let mut options: std::collections::HashMap<&str, Value> = std::collections::HashMap::new();
        options.insert("handle_token", Value::from(token));
        options.insert("interactive", Value::from(false));
        bus.call_method(
            Some(crate::portal::DESKTOP),
            crate::portal::PATH,
            Some("org.freedesktop.portal.Screenshot"),
            "Screenshot",
            &("", options),
        )
    });
    let results = match result {
        Ok(r) => r,
        Err(e) => {
            let _ = bus.close(); // unblocks the thread that was waiting for the answer
            return Err(e);
        }
    };
    let uri: String = results
        .get("uri")
        .and_then(|v| <String>::try_from(v.try_clone().ok()?).ok())
        .ok_or("the portal returned no picture")?;
    let path = percent_decode(uri.strip_prefix("file://").ok_or("unexpected portal URI")?);
    let img = image::open(&path).map_err(|e| e.to_string())?.to_rgba8();
    let _ = std::fs::remove_file(&path); // the portal leaves a copy in the user's pictures/tmp
    Ok(img)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// KWin's own screenshot interface: no helper process, no prompt, the whole workspace at native
/// resolution. KWin only answers clients it trusts; anything else falls through to the next route.
fn kwin_screenshot() -> Result<RgbaImage, String> {
    use std::collections::HashMap;
    use std::io::Read;
    use zbus::zvariant::{Fd, OwnedValue, Value};

    // Never wait for KWin long: a stuck call would block every later capture.
    let bus = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.method_timeout(Duration::from_secs(3)).build())
        .map_err(|e| e.to_string())?;
    let mut fds = [0 as libc::c_int; 2];
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    let (read_end, write_end) = unsafe { (std::fs::File::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    // Read while the call is in flight: the pipe is small and KWin writes the whole picture to it.
    let reader = std::thread::spawn(move || -> std::io::Result<Vec<u8>> {
        let mut data = Vec::new();
        let mut file = read_end;
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut chunk = vec![0u8; 1 << 20];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "KWin did not finish the picture"));
            }
            let mut pfd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
            let ready = unsafe { libc::poll(&mut pfd, 1, left.as_millis().min(1000) as i32) };
            if ready < 0 {
                return Err(std::io::Error::last_os_error());
            }
            if ready == 0 {
                continue;
            }
            match file.read(&mut chunk)? {
                0 => return Ok(data),
                n => data.extend_from_slice(&chunk[..n]),
            }
        }
    });
    let mut options: HashMap<&str, Value> = HashMap::new();
    options.insert("native-resolution", Value::from(true));
    options.insert("include-cursor", Value::from(false));
    let reply = bus.call_method(
        Some("org.kde.KWin"),
        "/org/kde/KWin/ScreenShot2",
        Some("org.kde.KWin.ScreenShot2"),
        "CaptureWorkspace",
        &(options, Fd::from(&write_end)),
    );
    drop(write_end); // KWin holds its own copy; the reader sees EOF when it is done
    let reply = reply.map_err(|e| e.to_string())?;
    let meta: HashMap<String, OwnedValue> = reply.body().deserialize().map_err(|e| e.to_string())?;
    let num = |k: &str| meta.get(k).and_then(|v| u32::try_from(v).ok()).ok_or_else(|| format!("no {k} in the reply"));
    let (w, h, stride, format) = (num("width")? as usize, num("height")? as usize, num("stride")? as usize, num("format")?);
    let data = reader.join().map_err(|_| "reader failed")?.map_err(|e| e.to_string())?;
    if w == 0 || h == 0 || data.len() < stride * h {
        return Err("KWin sent an incomplete picture".into());
    }
    // QImage formats: 4/5/6 are BGRA in memory (little endian), 16/17/18 are RGBA.
    let bgr = matches!(format, 4 | 5 | 6);
    if !bgr && !matches!(format, 16 | 17 | 18) {
        return Err(format!("unsupported QImage format {format}"));
    }
    let mut out = vec![255u8; w * h * 4];
    for y in 0..h {
        let row = &data[y * stride..y * stride + w * 4];
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        for (d, s) in dst.chunks_exact_mut(4).zip(row.chunks_exact(4)) {
            if bgr {
                d[0] = s[2]; d[1] = s[1]; d[2] = s[0];
            } else {
                d[0] = s[0]; d[1] = s[1]; d[2] = s[2];
            }
        }
    }
    RgbaImage::from_raw(w as u32, h as u32, out).ok_or_else(|| "bad image buffer".to_string())
}

/// Last resort on KDE when the portal is unavailable.
fn spectacle_screenshot() -> Result<RgbaImage, String> {
    let path = std::env::temp_dir().join(format!("pengo-spectacle-{}.png", std::process::id()));
    let mut child = std::process::Command::new("spectacle")
        .args(["-b", "-n", "-f", "-o"])
        .arg(&path)
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("spectacle took too long".into());
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    if !status.success() {
        return Err("spectacle failed".into());
    }
    let img = image::open(&path).map_err(|e| e.to_string())?.to_rgba8();
    let _ = std::fs::remove_file(&path);
    Ok(img)
}
