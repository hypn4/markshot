//! Show a frozen portal frame only on the explicitly bound layer-shell output.
//! The first commit has no buffer; the second has only zero-filled anonymous
//! memory. The approved stream must then show a public challenge on that
//! surface before the renderer can access any private pixels.

use std::{
    ffi::{c_char, c_int, c_long, c_short, c_uint, c_ulong, c_void},
    fmt::Display,
    fs::File,
    io,
    os::{
        fd::{AsFd, AsRawFd, FromRawFd, OwnedFd},
        unix::{fs::FileExt, net::UnixStream},
    },
    ptr::{self, NonNull},
    sync::mpsc::{Receiver, SyncSender, TryRecvError, sync_channel},
    thread,
    time::{Duration, Instant},
};

use libloading::Library;
use markshot::image_io::{MAX_PIXELS, SourceImage};
use tiny_skia::PixmapMut;
use wayland_client::{
    Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    backend::WaylandError,
    delegate_noop,
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry,
        wl_seat, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::{
    wp::viewporter::client::{wp_viewport, wp_viewporter},
    xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1},
};
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1 as shell, zwlr_layer_surface_v1 as layer,
};

use super::{Output, Space, StreamInfo};
use crate::capture::{
    Meta, Region, Result, hud,
    selector::{Event, Key, Selector},
};

/// Retain the verified connection and all output subscriptions across consent.
pub(super) struct Watch {
    session: Session<'static>,
    globals: Globals,
    outputs: Vec<Output>,
}

pub(super) fn watch(socket: UnixStream) -> Result<Watch> {
    let connection = Connection::from_socket(socket).map_err(wayland)?;
    let mut session = Session {
        queue: connection.new_event_queue(),
        connection,
        state: State::new(),
        check_live: None,
    };
    let (globals, outputs) = session.discover()?;
    Ok(Watch {
        session,
        globals,
        outputs,
    })
}

pub(super) fn overlay(
    watch: Watch,
    stream: &StreamInfo,
    meta: &Meta,
    image: &SourceImage,
    check_live: &dyn Fn() -> Result<()>,
    proof: &super::Proof,
) -> Result<Region> {
    check_live()?;
    let Watch {
        session,
        globals,
        outputs,
    } = watch;
    let mut session = Session {
        check_live: Some(check_live),
        ..session
    };
    // Dispatch all topology events queued during consent, including changes
    // that were undone before the portal returned the same logical rectangle.
    session.sync()?;
    let target = super::bind(stream, &outputs)?;
    session.state.placement.target = Some(target);
    session.state.selector = Some(Selector::new(meta));
    let (window, mut buffers) = Window::open(&session, &globals, target, meta.size)?;
    session.wait_for(|state| state.placement.configured)?;
    window.present(&mut session.state, 0, check_live, None)?;
    session.wait_for(|state| state.placement.ready())?;
    // Slot zero may still be owned by the compositor. Use the untouched
    // second slot for the public challenge on exactly the same layer.
    session.fence(stream, &outputs)?;
    buffers[1].paint(|dst| proof.paint(dst))?;
    session.fence(stream, &outputs)?;
    window.present(&mut session.state, 1, check_live, Some(proof))?;
    while !proof.confirmed()? {
        session.pump(15)?;
    }
    session.sync()?;
    session.state.start(stream, &outputs, window.size)?;

    with_renderer(
        move |i, selector| buffers[i].paint(|dst| hud::draw(dst, image, selector)),
        move |renderer| loop {
            if let Some(region) = session.state.selection {
                session.sync()?;
                session.state.verify(stream, &outputs)?;
                check_live()?;
                return Ok(region);
            }
            if session.state.paint.dirty
                && let Some(i) = session.state.paint.busy.iter().position(|busy| !busy)
            {
                check_live()?;
                // Coalesce motion into the next snapshot, never queue stale frames.
                session.state.paint.dirty = false;
                renderer.draw(i, session.state.selector()?.clone(), || session.pump(2))?;
                session.fence(stream, &outputs)?;
                if session.state.selection.is_none() {
                    window.present(&mut session.state, i, check_live, None)?;
                    session.state.paint.shown = true;
                }
            } else {
                session.pump(50)?;
            }
        },
    )
}

struct Renderer {
    jobs: SyncSender<(usize, Selector)>,
    done: Receiver<Result<()>>,
}

impl Renderer {
    fn draw(
        &self,
        i: usize,
        selector: Selector,
        mut service: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        self.jobs.send((i, selector)).map_err(wayland)?;
        loop {
            match self.done.try_recv() {
                Ok(result) => return result,
                Err(TryRecvError::Empty) => service()?,
                Err(error) => return Err(wayland(error)),
            }
        }
    }
}

/// One scoped worker borrows the frozen image. The caller owns the window in
/// `interact`, so any failure unmaps it before waiting for an unfinished draw.
fn with_renderer(
    mut draw: impl FnMut(usize, &Selector) -> Result<()> + Send,
    interact: impl FnOnce(&Renderer) -> Result<Region>,
) -> Result<Region> {
    thread::scope(|scope| {
        let (jobs, work) = sync_channel(1);
        let (completed, done) = sync_channel(1);
        let worker = thread::Builder::new()
            .spawn_scoped(scope, move || {
                for (i, selector) in work {
                    if completed.send(draw(i, &selector)).is_err() {
                        break;
                    }
                }
            })
            .map_err(wayland)?;
        let result = interact(&Renderer { jobs, done });
        worker.join().map_err(|_| "Wayland renderer failed")?;
        result
    })
}

fn wayland(error: impl Display) -> String {
    format!("Wayland overlay: {error}")
}

struct Session<'a> {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    check_live: Option<&'a dyn Fn() -> Result<()>>,
}

impl Session<'_> {
    fn discover(&mut self) -> Result<(Globals, Vec<Output>)> {
        let qh = self.queue.handle();
        self.connection.display().get_registry(&qh, ());
        self.sync()?;
        let globals = self
            .state
            .globals
            .take()
            .ok_or("missing Wayland registry")?;
        let manager = globals
            .manager
            .as_ref()
            .ok_or("Wayland requires xdg-output")?;
        for (i, monitor) in self.state.monitors.iter().enumerate() {
            manager.get_xdg_output(&monitor.proxy, &qh, i);
        }
        self.sync()?;
        if !self.state.devices {
            return Err("Wayland requires a pointer and keyboard on one seat".into());
        }
        let outputs = self
            .state
            .monitors
            .iter()
            .map(Monitor::resolve)
            .collect::<Result<_>>()?;
        Ok((globals, outputs))
    }

    // Include layout changes during drawing and any notifications already
    // queued after the barrier, before submitting either kind of content.
    fn fence(&mut self, stream: &StreamInfo, outputs: &[Output]) -> Result<()> {
        self.sync()?;
        self.pump(0)?;
        self.state.verify(stream, outputs)
    }

    fn sync(&mut self) -> Result<()> {
        self.state.synced = false;
        self.connection.display().sync(&self.queue.handle(), ());
        self.wait_for(|state| state.synced)
    }

    fn wait_for(&mut self, ready: impl Fn(&State) -> bool) -> Result<()> {
        let start = Instant::now();
        while !ready(&self.state) {
            if start.elapsed() >= Duration::from_secs(5) {
                return Err("Wayland did not confirm overlay placement or focus".into());
            }
            self.pump(50)?;
        }
        Ok(())
    }

    fn pump(&mut self, timeout: c_int) -> Result<()> {
        self.queue.flush().map_err(wayland)?;
        if let Some(guard) = self.queue.prepare_read()
            && readable(guard.connection_fd().as_raw_fd(), timeout)?
        {
            match guard.read() {
                Ok(_) => {}
                Err(WaylandError::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) => return Err(wayland(e)),
            }
        }
        self.queue
            .dispatch_pending(&mut self.state)
            .map_err(wayland)?;
        self.state.check()?;
        if let Some(check_live) = self.check_live {
            check_live()?;
        }
        Ok(())
    }
}

#[derive(Default)]
struct Globals {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    manager: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    shell: Option<shell::ZwlrLayerShellV1>,
    viewporter: Option<wp_viewporter::WpViewporter>,
    seat: Option<wl_seat::WlSeat>,
}

struct Monitor {
    id: u32,
    proxy: wl_output::WlOutput,
    position: Option<[i32; 2]>,
    size: Option<[i32; 2]>,
    scale: i32,
    done: bool,
}

impl Monitor {
    fn resolve(&self) -> Result<Output> {
        let invalid = "incomplete Wayland logical output geometry";
        let [w, h] = self.size.ok_or(invalid)?;
        if !self.done || self.scale <= 0 || w <= 0 || h <= 0 {
            return Err(invalid.into());
        }
        Ok(Output {
            id: self.id,
            space: Space::Wayland,
            position: self.position.ok_or(invalid)?,
            size: [w.unsigned_abs(), h.unsigned_abs()],
        })
    }
}

#[derive(Default)]
struct Placement {
    target: Option<Output>,
    configured: bool,
    entered: bool,
    focused: bool,
}

impl Placement {
    fn ready(&self) -> bool {
        self.configured && self.entered && self.focused
    }
}

#[derive(Default)]
struct Paint {
    busy: [bool; 2],
    dirty: bool,
    shown: bool,
}

struct State {
    globals: Option<Globals>,
    monitors: Vec<Monitor>,
    placement: Placement,
    paint: Paint,
    format: wl_shm::Format,
    selector: Option<Selector>,
    pointer: Option<[f64; 2]>,
    pointer_scale: Option<[f64; 2]>,
    keyboard: Keyboard,
    devices: bool,
    synced: bool,
    failure: Option<String>,
    selection: Option<Region>,
}

impl State {
    fn new() -> Self {
        Self {
            globals: Some(Globals::default()),
            monitors: Vec::new(),
            placement: Placement::default(),
            paint: Paint::default(),
            format: wl_shm::Format::Xrgb8888,
            selector: None,
            pointer: None,
            pointer_scale: None,
            keyboard: Keyboard::default(),
            devices: false,
            synced: false,
            failure: None,
            selection: None,
        }
    }

    fn selector(&self) -> Result<&Selector> {
        self.selector
            .as_ref()
            .ok_or_else(|| "Wayland selection has not started".into())
    }

    fn check(&self) -> Result<()> {
        if let Some(error) = &self.failure {
            return Err(error.clone());
        }
        Ok(())
    }

    fn lost(&mut self) {
        self.selection = None;
        self.input(Event::MappingLost);
    }

    fn configure(&mut self, size: [u32; 2]) {
        if self
            .placement
            .target
            .is_some_and(|target| target.size == size)
        {
            self.placement.configured = true;
            self.paint.dirty = true;
        } else {
            self.lost();
        }
    }

    fn enter(&mut self, id: Option<u32>) {
        if self
            .placement
            .target
            .is_some_and(|target| Some(target.id) == id)
        {
            self.placement.entered = true;
        } else {
            self.lost();
        }
    }

    fn verify(&self, stream: &StreamInfo, outputs: &[Output]) -> Result<()> {
        self.check()?;
        if !self.placement.ready() || Some(super::bind(stream, outputs)?) != self.placement.target {
            return Err("Wayland overlay placement is not verified".into());
        }
        Ok(())
    }

    fn start(&mut self, stream: &StreamInfo, outputs: &[Output], backing: [u32; 2]) -> Result<()> {
        self.verify(stream, outputs)?;
        let units = backing.map(f64::from);
        let size = self.selector()?.size;
        self.pointer_scale = Some([0, 1].map(|i| units[i] / f64::from(stream.size[i])));
        self.input(Event::View {
            offset: [0.0; 2],
            units_per_pixel: [0, 1].map(|i| units[i] / f64::from(size[i])),
        });
        if let Some(point) = self.pointer {
            self.motion(point);
        }
        for key in [Key::Shift, Key::Slow, Key::Zoom] {
            if self.keyboard.held.iter().any(|&(_, held)| held == key) {
                self.input(Event::Key { key, pressed: true });
            }
        }
        self.check()
    }

    fn input(&mut self, event: Event) {
        if self.failure.is_some() || self.selection.is_some() {
            return;
        }
        let Some(selector) = &mut self.selector else {
            // Losses before the portal responds invalidate the watch itself.
            self.failure = Some("Wayland output changed during monitor selection".into());
            return;
        };
        match selector.input(event) {
            Ok(selection) => {
                self.selection = selection;
                self.paint.dirty = true;
            }
            Err(error) => self.failure = Some(error),
        }
    }

    fn motion(&mut self, point: [f64; 2]) {
        self.pointer = Some(point);
        if let Some(scale) = self.pointer_scale {
            self.input(Event::Pointer([0, 1].map(|i| point[i] * scale[i])));
        }
    }

    fn button(&mut self, event: Event) {
        if self.paint.shown
            && let Some(point) = self.pointer
        {
            self.motion(point);
            self.input(event);
        }
    }

    fn key(&mut self, code: u32, pressed: bool) {
        let Some(key) = self.keyboard.change(code, pressed) else {
            return;
        };
        if self.pointer_scale.is_some() || (key == Key::Escape && pressed) {
            self.input(Event::Key { key, pressed });
        }
    }
}

#[derive(Default)]
struct Keyboard {
    map: Option<Keymap>,
    group: u32,
    initial: Option<Vec<u8>>,
    held: Vec<(u32, Key)>,
}

impl Keyboard {
    fn change(&mut self, code: u32, pressed: bool) -> Option<Key> {
        if pressed {
            let sym = self
                .map
                .as_ref()
                .and_then(|map| map.symbol(code, self.group));
            let key = shortcut(code, sym)?;
            self.held.push((code, key));
            Some(key)
        } else {
            // Release the original binding even after a layout change, and
            // keep a modifier active until its last physical key comes up.
            let i = self.held.iter().position(|&(down, _)| down == code)?;
            let (_, key) = self.held.swap_remove(i);
            (!self.held.iter().any(|&(_, other)| other == key)).then_some(key)
        }
    }
}

fn shortcut(code: u32, symbol: Option<u32>) -> Option<Key> {
    // Level zero of the active layout: Ctrl/Shift do not consume shortcuts.
    // Keep physical controls usable with no XKB map or a non-Latin alphabet.
    match symbol {
        Some(0xff1b) => return Some(Key::Escape),
        Some(0xff51) => return Some(Key::Left),
        Some(0xff52) => return Some(Key::Up),
        Some(0xff53) => return Some(Key::Right),
        Some(0xff54) => return Some(Key::Down),
        Some(0xffe1 | 0xffe2) => return Some(Key::Shift),
        Some(0xffe3 | 0xffe4) => return Some(Key::Slow),
        Some(sym @ 0..=127) => {
            return match char::from_u32(sym)?.to_ascii_lowercase() {
                'a' => Some(Key::Left),
                'd' => Some(Key::Right),
                'w' => Some(Key::Up),
                's' => Some(Key::Down),
                'z' => Some(Key::Zoom),
                'l' => Some(Key::Lens),
                _ => None,
            };
        }
        _ => {}
    }
    match code {
        1 => Some(Key::Escape),
        30 | 105 => Some(Key::Left),
        32 | 106 => Some(Key::Right),
        17 | 103 => Some(Key::Up),
        31 | 108 => Some(Key::Down),
        38 => Some(Key::Lens),
        42 | 54 => Some(Key::Shift),
        29 | 97 => Some(Key::Slow),
        44 => Some(Key::Zoom),
        _ => None,
    }
}

// libxkbcommon 1.7.0, include/xkbcommon/xkbcommon.h. Use only the compositor
// keymap; the context has neither include paths nor environment defaults.
type Unref = unsafe extern "C" fn(*mut c_void);
type Symbols = unsafe extern "C" fn(*mut c_void, u32, u32, u32, *mut *const u32) -> c_int;

struct Keymap {
    map: NonNull<c_void>,
    symbols: Symbols,
    unref: Unref,
    _library: Library,
}

impl Keymap {
    fn read(fd: OwnedFd, size: u32) -> Result<Option<Self>> {
        type Context = unsafe extern "C" fn(c_uint) -> *mut c_void;
        type Compile =
            unsafe extern "C" fn(*mut c_void, *const c_char, c_uint, c_uint) -> *mut c_void;

        if !(2..=4 * 1024 * 1024).contains(&size) {
            return Err("invalid Wayland keymap size".into());
        }
        // SAFETY: Load the system XKB ABI, if available, by its fixed soname.
        let Ok(library) = (unsafe { Library::new("libxkbcommon.so.0") }) else {
            return Ok(None);
        };
        let mut text = vec![0; size as usize];
        File::from(fd)
            .read_exact_at(&mut text, 0)
            .map_err(wayland)?;
        let text = std::ffi::CStr::from_bytes_with_nul(&text).map_err(wayland)?;
        // SAFETY: Signatures match the public C header. The bounded string
        // lives through compilation and the keymap retains its context.
        unsafe {
            let context = library.get::<Context>("xkb_context_new").map_err(wayland)?;
            let release = library.get::<Unref>("xkb_context_unref").map_err(wayland)?;
            let compile = library
                .get::<Compile>("xkb_keymap_new_from_string")
                .map_err(wayland)?;
            let symbols = *library
                .get::<Symbols>("xkb_keymap_key_get_syms_by_level")
                .map_err(wayland)?;
            let unref = *library.get::<Unref>("xkb_keymap_unref").map_err(wayland)?;
            let ctx = NonNull::new(context(3)).ok_or("could not create XKB context")?;
            let map = compile(ctx.as_ptr(), text.as_ptr(), 1, 0);
            release(ctx.as_ptr());
            let map = NonNull::new(map).ok_or("invalid Wayland XKB keymap")?;
            Ok(Some(Self {
                map,
                symbols,
                unref,
                _library: library,
            }))
        }
    }

    fn symbol(&self, code: u32, group: u32) -> Option<u32> {
        let mut syms = ptr::null();
        // SAFETY: wl_keyboard uses evdev keycodes, eight below XKB's.
        // The returned symbols are borrowed from the live keymap.
        unsafe {
            let count = (self.symbols)(
                self.map.as_ptr(),
                code.checked_add(8)?,
                group,
                0,
                &raw mut syms,
            );
            (count == 1).then(|| *syms)
        }
    }
}

impl Drop for Keymap {
    fn drop(&mut self) {
        // SAFETY: Release the sole owned reference before unloading the library.
        unsafe { (self.unref)(self.map.as_ptr()) };
    }
}

struct Window {
    connection: Connection,
    surface: wl_surface::WlSurface,
    role: layer::ZwlrLayerSurfaceV1,
    size: [u32; 2],
    buffers: [wl_buffer::WlBuffer; 2],
}

impl Window {
    fn open(
        session: &Session<'_>,
        globals: &Globals,
        target: Output,
        frame: [u32; 2],
    ) -> Result<(Self, [Buffer; 2])> {
        let monitor = session
            .state
            .monitors
            .iter()
            .find(|m| m.id == target.id)
            .ok_or("Wayland output disappeared")?;
        let compositor = globals
            .compositor
            .as_ref()
            .ok_or("Wayland requires wl_compositor v3")?;
        let shell = globals
            .shell
            .as_ref()
            .ok_or("Wayland requires layer-shell")?;
        let shm = globals.shm.as_ref().ok_or("Wayland requires wl_shm")?;
        let qh = session.queue.handle();
        let surface = compositor.create_surface(&qh, ());
        let role = shell.get_layer_surface(
            &surface,
            Some(&monitor.proxy),
            shell::Layer::Overlay,
            "markshot".into(),
            &qh,
            (),
        );
        role.set_anchor(layer::Anchor::all());
        role.set_size(0, 0);
        role.set_exclusive_zone(-1);
        role.set_keyboard_interactivity(layer::KeyboardInteractivity::Exclusive);
        // Both xdg-output and the delivered frame are in viewing orientation.
        // Viewporter keeps one backing pixel per delivered pixel even at
        // fractional desktop scales. Otherwise use core integer buffer scale.
        let size = if let Some(viewporter) = &globals.viewporter {
            let viewport = viewporter.get_viewport(&surface, &qh, ());
            viewport.set_destination(
                i32::try_from(target.size[0]).map_err(wayland)?,
                i32::try_from(target.size[1]).map_err(wayland)?,
            );
            frame
        } else {
            surface.set_buffer_scale(monitor.scale);
            let scale = monitor.scale.unsigned_abs();
            let [w, h] = target.size;
            [
                w.checked_mul(scale).ok_or("Wayland surface too wide")?,
                h.checked_mul(scale).ok_or("Wayland surface too tall")?,
            ]
        };
        surface.commit();
        let format = session.state.format;
        let (first, a) = Buffer::new(shm, &qh, size, format, 0)?;
        let (second, b) = Buffer::new(shm, &qh, size, format, 1)?;
        let window = Self {
            connection: session.connection.clone(),
            surface,
            role,
            size,
            buffers: [first, second],
        };
        Ok((window, [a, b]))
    }

    fn present(
        &self,
        state: &mut State,
        i: usize,
        check_live: &dyn Fn() -> Result<()>,
        challenge: Option<&super::Proof>,
    ) -> Result<()> {
        state.paint.busy[i] = true;
        self.surface.attach(Some(&self.buffers[i]), 0, 0);
        self.surface.damage(0, 0, i32::MAX, i32::MAX);
        check_live()?;
        if let Some(proof) = challenge {
            // Arm before commit: a static output may emit only one fresh frame.
            proof.arm();
        }
        self.surface.commit();
        self.connection.flush().map_err(wayland)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // Tear down even on cancellation, a lost grant or a dispatch error.
        self.role.destroy();
        self.surface.destroy();
        for buffer in &self.buffers {
            buffer.destroy();
        }
        let _ = self.connection.flush();
    }
}

// Linux libc ABI: memfd_create(2), fcntl(2), mmap(2), poll(2).
#[repr(C)]
struct PollFd {
    fd: c_int,
    events: c_short,
    revents: c_short,
}

unsafe extern "C" {
    fn poll(fds: *mut PollFd, count: c_ulong, timeout: c_int) -> c_int;
    fn memfd_create(name: *const c_char, flags: c_uint) -> c_int;
    fn fcntl(fd: c_int, cmd: c_int, ...) -> c_int;
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: c_int,
        flags: c_int,
        fd: c_int,
        offset: c_long,
    ) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> c_int;
}

fn readable(fd: c_int, timeout: c_int) -> Result<bool> {
    const POLLIN: c_short = 1;
    let mut descriptor = PollFd {
        fd,
        events: POLLIN,
        revents: 0,
    };
    // SAFETY: One live pollfd and a finite timeout, including while idle.
    let n = unsafe { poll(&raw mut descriptor, 1, timeout) };
    if n < 0 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(false);
        }
        return Err(wayland(error));
    }
    if descriptor.revents & !POLLIN != 0 {
        return Err("Wayland connection lost".into());
    }
    Ok(n > 0)
}

struct Buffer {
    data: NonNull<u8>,
    len: usize,
    format: wl_shm::Format,
    size: [u32; 2],
}

// SAFETY: A Buffer exclusively owns its mmap, with no thread-affine handles.
// After painting the public challenge ownership transfers to the worker,
// which writes only on a job for a new or released slot.
unsafe impl Send for Buffer {}

impl Buffer {
    fn new(
        shm: &wl_shm::WlShm,
        qh: &QueueHandle<State>,
        size: [u32; 2],
        format: wl_shm::Format,
        index: usize,
    ) -> Result<(wl_buffer::WlBuffer, Self)> {
        const MFD_CLOEXEC: c_uint = 1;
        const MFD_ALLOW_SEALING: c_uint = 2;
        const F_ADD_SEALS: c_int = 1033;
        const FIXED_SIZE: c_int = 1 | 2 | 4; // SEAL_SEAL | SEAL_SHRINK | SEAL_GROW
        const READ_WRITE: c_int = 1 | 2;
        const MAP_SHARED: c_int = 1;

        let [width, height] = size;
        let pixels = u64::from(width) * u64::from(height);
        if pixels == 0 || pixels > MAX_PIXELS {
            return Err("Wayland preview exceeds the pixel limit".into());
        }
        let len = usize::try_from(pixels * 4).map_err(wayland)?;
        let bytes = i32::try_from(len).map_err(wayland)?;
        let w = i32::try_from(width).map_err(wayland)?;
        let h = i32::try_from(height).map_err(wayland)?;
        // SAFETY: NUL-terminated name and Linux memfd flags. No filesystem path.
        let fd = unsafe { memfd_create(c"markshot".as_ptr(), MFD_CLOEXEC | MFD_ALLOW_SEALING) };
        if fd < 0 {
            return Err(wayland(io::Error::last_os_error()));
        }
        // SAFETY: The successful call transferred a new file descriptor.
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(pixels * 4).map_err(wayland)?;
        // SAFETY: The descriptor is live and this command takes an int argument.
        if unsafe { fcntl(fd, F_ADD_SEALS, FIXED_SIZE) } < 0 {
            return Err(wayland(io::Error::last_os_error()));
        }
        // SAFETY: Map exactly the sealed file length, with a page-aligned offset.
        let ptr = unsafe { mmap(ptr::null_mut(), len, READ_WRITE, MAP_SHARED, fd, 0) };
        if ptr.addr() == usize::MAX {
            return Err(wayland(io::Error::last_os_error()));
        }
        let data = NonNull::new(ptr.cast()).ok_or("null Wayland buffer mapping")?;
        let pool = shm.create_pool(file.as_fd(), bytes, qh, ());
        let proxy = pool.create_buffer(0, w, h, w * 4, format, qh, index);
        pool.destroy();
        Ok((
            proxy,
            Self {
                data,
                len,
                format,
                size,
            },
        ))
    }

    fn paint(&mut self, draw: impl FnOnce(&mut PixmapMut<'_>) -> Result<()>) -> Result<()> {
        // SAFETY: This slot is either new or released by the compositor. The
        // fixed-size mapping outlives the unique slice and the draw call.
        let data = unsafe { std::slice::from_raw_parts_mut(self.data.as_ptr(), self.len) };
        let mut dst = PixmapMut::from_bytes(data, self.size[0], self.size[1])
            .ok_or("invalid Wayland buffer dimensions")?;
        draw(&mut dst)?;
        if self.format == wl_shm::Format::Xrgb8888 {
            for pixel in dst.data_mut().as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
        }
        Ok(())
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // The compositor owns its own reference to the memfd. Never truncate
        // or recycle a busy buffer, even when the client disconnects.
        // SAFETY: This is the unique matching unmap of a successful mmap.
        unsafe { munmap(self.data.as_ptr().cast(), self.len) };
    }
}

delegate_noop!(State: ignore wl_compositor::WlCompositor);
delegate_noop!(State: ignore wl_shm_pool::WlShmPool);
delegate_noop!(State: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
delegate_noop!(State: ignore shell::ZwlrLayerShellV1);
delegate_noop!(State: ignore wp_viewporter::WpViewporter);
delegate_noop!(State: ignore wp_viewport::WpViewport);

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        else {
            state.lost();
            return;
        };
        let Some(globals) = &mut state.globals else {
            if matches!(interface.as_str(), "wl_output" | "wl_seat") {
                state.lost();
            }
            return;
        };
        match interface.as_str() {
            "wl_compositor" if version >= 3 => {
                globals.compositor = Some(registry.bind(name, 3, qh, ()));
            }
            "wl_shm" => globals.shm = Some(registry.bind(name, 1, qh, ())),
            "wp_viewporter" => globals.viewporter = Some(registry.bind(name, 1, qh, ())),
            "zwlr_layer_shell_v1" => globals.shell = Some(registry.bind(name, 1, qh, ())),
            // In v1, xdg_output.done delimits the logical geometry itself.
            "zxdg_output_manager_v1" => globals.manager = Some(registry.bind(name, 1, qh, ())),
            "wl_output" if version >= 2 => {
                state.monitors.push(Monitor {
                    id: name,
                    proxy: registry.bind(name, 2, qh, state.monitors.len()),
                    position: None,
                    size: None,
                    scale: 1,
                    done: false,
                });
            }
            "wl_seat" if globals.seat.is_none() => {
                globals.seat = Some(registry.bind(name, 1, qh, ()));
            }
            "wl_output" | "wl_seat" => state.lost(),
            _ => {}
        }
    }
}

impl Dispatch<wl_output::WlOutput, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_output::WlOutput,
        event: wl_output::Event,
        &i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_output::Event::Scale { factor } if !state.monitors[i].done => {
                state.monitors[i].scale = factor;
            }
            wl_output::Event::Geometry { .. }
            | wl_output::Event::Mode { .. }
            | wl_output::Event::Scale { .. }
                if state.monitors[i].done =>
            {
                state.lost();
            }
            _ => {}
        }
    }
}

impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &zxdg_output_v1::ZxdgOutputV1,
        event: zxdg_output_v1::Event,
        &i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // After discovery the snapshot is immutable. Do not wait for done or
        // try rebinding if a topology change could invalidate that snapshot.
        if state.monitors[i].done {
            state.lost();
            return;
        }
        let monitor = &mut state.monitors[i];
        match event {
            zxdg_output_v1::Event::LogicalPosition { x, y } => monitor.position = Some([x, y]),
            zxdg_output_v1::Event::LogicalSize { width, height } => {
                monitor.size = Some([width, height]);
            }
            zxdg_output_v1::Event::Done => monitor.done = true,
            _ => {}
        }
    }
}

impl Dispatch<layer::ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        role: &layer::ZwlrLayerSurfaceV1,
        event: layer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let layer::Event::Configure {
            serial,
            width,
            height,
        } = event
        {
            role.ack_configure(serial);
            state.configure([width, height]);
        } else {
            state.lost();
        }
    }
}

impl Dispatch<wl_surface::WlSurface, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_surface::WlSurface,
        event: wl_surface::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_surface::Event::Enter { output } => {
                let id = state
                    .monitors
                    .iter()
                    .find(|m| m.proxy == output)
                    .map(|m| m.id);
                state.enter(id);
            }
            wl_surface::Event::Leave { .. } => state.lost(),
            _ => {}
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        state.synced = true;
    }
}

impl Dispatch<wl_shm::WlShm, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_shm::WlShm,
        event: wl_shm::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_shm::Event::Format {
            format: WEnum::Value(wl_shm::Format::Xbgr8888),
        } = event
        {
            state.format = wl_shm::Format::Xbgr8888;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, usize> for State {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        &i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.paint.busy[i] = false;
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_seat::Event::Capabilities { capabilities } = event {
            let required = wl_seat::Capability::Pointer | wl_seat::Capability::Keyboard;
            if !matches!(capabilities, WEnum::Value(caps) if caps.contains(required)) {
                state.lost();
            } else if !state.devices {
                seat.get_pointer(qh, ());
                seat.get_keyboard(qh, ());
                state.devices = true;
            }
        }
    }
}

impl Dispatch<wl_pointer::WlPointer, ()> for State {
    fn event(
        state: &mut Self,
        pointer: &wl_pointer::WlPointer,
        event: wl_pointer::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                pointer.set_cursor(serial, None, 0, 0);
                state.motion([surface_x, surface_y]);
            }
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.motion([surface_x, surface_y]);
            }
            wl_pointer::Event::Button {
                button: 0x110,
                state: button,
                ..
            } => match button {
                WEnum::Value(wl_pointer::ButtonState::Pressed) => state.button(Event::Down),
                WEnum::Value(wl_pointer::ButtonState::Released) => state.button(Event::Up),
                _ => state.lost(),
            },
            wl_pointer::Event::Leave { .. } => state.lost(),
            _ => {}
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for State {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap { format, fd, size } => {
                if matches!(format, WEnum::Value(wl_keyboard::KeymapFormat::XkbV1)) {
                    match Keymap::read(fd, size) {
                        Ok(map) => state.keyboard.map = map,
                        Err(error) => state.failure = Some(error),
                    }
                } else {
                    state.keyboard.map = None;
                }
            }
            wl_keyboard::Event::Enter { keys, .. } => {
                // The following modifiers event supplies the initial group.
                state.keyboard.initial = Some(keys);
            }
            wl_keyboard::Event::Modifiers { group, .. } => {
                state.keyboard.group = group;
                if let Some(keys) = state.keyboard.initial.take() {
                    for &bytes in keys.as_chunks::<4>().0 {
                        let _ = state.keyboard.change(u32::from_ne_bytes(bytes), true);
                    }
                    state.placement.focused = true;
                }
            }
            wl_keyboard::Event::Leave { .. } => state.lost(),
            wl_keyboard::Event::Key {
                key, state: button, ..
            } => match button {
                WEnum::Value(wl_keyboard::KeyState::Pressed) => state.key(key, true),
                WEnum::Value(wl_keyboard::KeyState::Released) => state.key(key, false),
                _ => {}
            },
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Event, Key, Meta, Output, Result, Space, State, StreamInfo, shortcut, with_renderer,
    };
    use crate::capture::Rotation;
    use std::sync::mpsc::{RecvTimeoutError, channel};
    use std::time::Duration;

    const STREAM: StreamInfo = StreamInfo {
        space: Space::Wayland,
        position: [-8, 0],
        size: [8, 6],
    };
    const TARGET: Output = Output {
        id: 23,
        space: Space::Wayland,
        position: [-8, 0],
        size: [8, 6],
    };

    fn configured() -> State {
        let mut state = State::new();
        state.selector = Some(super::Selector::new(&Meta {
            size: [12, 8],
            rotation: Rotation::R90,
            stable_id: None,
            scale: None,
            number: None,
        }));
        state.placement.target = Some(TARGET);
        state.configure([8, 6]);
        state.placement.focused = true;
        state
    }

    #[test]
    fn clicks_on_the_public_challenge_do_not_select_but_escape_cancels() -> Result<()> {
        let mut state = configured();
        state.enter(Some(23));
        state.motion([1.0, 1.0]);
        state.button(Event::Down);
        state.motion([4.0, 3.0]);
        state.button(Event::Up);
        state.check()?;
        assert_eq!(state.selection, None);
        state.key(1, true);
        assert!(state.check().is_err());
        Ok(())
    }

    #[test]
    fn cancellation_unmaps_before_an_in_flight_redraw_finishes() -> Result<()> {
        let mut state = configured();
        state.enter(Some(23));
        state.start(&STREAM, &[TARGET], [12, 8])?;
        // Keep the renderer occupied until the window owner is dropped. A
        // join before teardown would leave the previous preview visible.
        let (window, hidden) = channel::<()>();
        let (started, drawing) = channel();
        let result = with_renderer(
            move |_, _| {
                started.send(()).unwrap();
                assert_eq!(
                    hidden.recv_timeout(Duration::from_secs(2)),
                    Err(RecvTimeoutError::Disconnected)
                );
                Ok(())
            },
            move |renderer| {
                let _window = window;
                renderer.draw(0, state.selector()?.clone(), || {
                    drawing.recv().unwrap();
                    state.key(1, true);
                    state.check()
                })?;
                Ok([0, 0, 1, 1])
            },
        );
        assert_eq!(result, Err("cancelled".into()));
        Ok(())
    }

    #[test]
    fn layout_symbols_drive_letters_and_held_zoom_releases_by_code() -> Result<()> {
        // AZERTY: the US W position selects zoom, not an upward nudge.
        let mut state = configured();
        state.enter(Some(23));
        let zoom = shortcut(17, Some(u32::from(b'z'))).unwrap();
        state.keyboard.held.push((17, zoom));
        state.start(&STREAM, &[TARGET], [12, 8])?;
        assert_eq!(state.selector()?.view()?.units_per_pixel, [10.0; 2]);
        state.key(17, false);
        assert_eq!(state.selector()?.view()?.units_per_pixel, [1.0; 2]);
        for (code, symbol, key) in [
            (44, b'W', Key::Up),
            (16, b'a', Key::Left),
            (31, b's', Key::Down),
            (32, b'd', Key::Right),
            (25, b'l', Key::Lens),
        ] {
            assert_eq!(shortcut(code, Some(u32::from(symbol))), Some(key));
        }
        assert_eq!(shortcut(44, Some(u32::from(b'y'))), None);
        Ok(())
    }

    #[test]
    fn a_topology_change_during_consent_survives_matching_final_geometry() {
        let mut state = State::new();
        state.lost();
        state.selector = configured().selector;
        state.placement.target = Some(TARGET);
        state.configure(TARGET.size);
        state.enter(Some(TARGET.id));
        state.placement.focused = true;
        assert!(state.start(&STREAM, &[TARGET], [12, 8]).is_err());
    }

    #[test]
    fn no_preview_on_partial_enter_or_same_size_replacement() {
        let mut state = configured();
        assert!(state.start(&STREAM, &[TARGET], [12, 8]).is_err());
        state.enter(Some(23));
        let replacement = Output { id: 42, ..TARGET };
        assert!(state.start(&STREAM, &[replacement], [12, 8]).is_err());
        state.enter(Some(42));
        state.enter(Some(23));
        assert!(state.start(&STREAM, &[TARGET], [12, 8]).is_err());
        assert!(state.selector().unwrap().view().is_err());
    }

    #[test]
    fn scaled_pointer_and_release_use_the_same_backing_units() -> Result<()> {
        let mut state = configured();
        state.enter(Some(23));
        state.motion([2.0, 3.0]);
        state.start(&STREAM, &[TARGET], [16, 12])?;
        state.paint.shown = true;
        state.button(Event::Down);
        state.motion([4.0, 4.5]);
        // Logical [2,3]..[4,4.5] maps to [3,4]..[6,6] in the delivered frame.
        // A repeated position on button-up must not undo the keyboard nudge.
        state.key(106, true);
        state.key(106, false);
        state.button(Event::Up);
        assert_eq!(state.selection, Some([3, 4, 4, 2]));
        // A configure arriving with the release still invalidates the result.
        state.configure([7, 6]);
        assert!(state.verify(&STREAM, &[TARGET]).is_err());
        Ok(())
    }
}
