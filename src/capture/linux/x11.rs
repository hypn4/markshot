//! X11 is a presentation and input backend only. The portal frame stays borrowed.
use std::{error::Error, sync::mpsc, thread, time::Duration};

use markshot::image_io::SourceImage;
use x11rb::{
    CURRENT_TIME, NONE,
    connection::{Connection, RequestConnection},
    protocol::{
        Event as XEvent,
        randr::{self, ConnectionExt as _},
        xproto::{self as x, ConnectionExt as _, EventMask, GrabMode, GrabStatus},
    },
    reexports::x11rb_protocol::parse_display::parse_display,
    rust_connection::RustConnection,
};

use super::{Output, Space, StreamInfo, bind};
use crate::capture::{
    Meta, Region, Result, frame, hud,
    selector::{Event, Key, Selector},
};

type Native<T> = Result<T, Box<dyn Error>>;
type Live<'a> = &'a dyn Fn() -> Result<()>;

/// One connection from before the portal picker until the preview disappears.
/// Reopening `DISPLAY` after approval would lose transient `RandR` notifications.
pub(super) struct Watch {
    conn: RustConnection,
    initial: Topology,
}

#[derive(PartialEq, Eq)]
struct Topology {
    timestamp: x::Timestamp,
    config_timestamp: x::Timestamp,
    outputs: Vec<Output>,
}

impl Topology {
    fn before_map(&self, current: &Self, pending: Option<&XEvent>) -> Native<()> {
        // No input or mapped window yet. Even if positions and output IDs have
        // returned to their old values, an intervening change invalidates consent.
        if pending.is_some() || current != self {
            return Err("X11 layout changed during monitor approval".into());
        }
        Ok(())
    }
}

pub(super) fn watch(display: &str) -> Result<Watch> {
    connect(display).map_err(|e| format!("X11 monitor watch: {e}"))
}

pub(super) fn overlay(
    watch: Watch,
    stream: &StreamInfo,
    meta: &Meta,
    image: &SourceImage,
    check_live: Live<'_>,
    proof: &super::Proof,
) -> Result<Region> {
    select(watch, stream, meta, image, check_live, proof).map_err(|e| format!("X11 overlay: {e}"))
}

fn connect(display: &str) -> Native<Watch> {
    // The session policy already requires a local DISPLAY. Force the Unix transport
    // so the library cannot fall back to a forwarded TCP display.
    let display = parse_display(Some(display))?;
    let name = format!("unix/:{}.{}", display.display, display.screen);
    let (conn, _) = x11rb::connect(Some(&name))?;
    if conn.setup().roots.len() != 1 || conn.extension_information("XWAYLAND")?.is_some() {
        return Err("cannot verify a unique native X11 screen".into());
    }
    let version = conn.randr_query_version(1, 3)?.reply()?;
    if (version.major_version, version.minor_version) < (1, 3) {
        return Err("RandR 1.3 or newer is required".into());
    }
    // Subscribe before taking the first snapshot, not after the window is mapped.
    let mask = randr::NotifyMask::SCREEN_CHANGE
        | randr::NotifyMask::CRTC_CHANGE
        | randr::NotifyMask::OUTPUT_CHANGE;
    conn.randr_select_input(conn.setup().roots[0].root, mask)?
        .check()?;
    let initial = topology(&conn)?;
    Ok(Watch { conn, initial })
}

fn topology(conn: &RustConnection) -> Native<Topology> {
    let screen = &conn.setup().roots[0];
    let resources = conn
        .randr_get_screen_resources_current(screen.root)?
        .reply()?;
    let mut outputs = Vec::with_capacity(resources.outputs.len());
    for crtc in resources.crtcs {
        let info = conn
            .randr_get_crtc_info(crtc, resources.config_timestamp)?
            .reply()?;
        if info.status != randr::SetConfig::SUCCESS {
            return Err("RandR configuration changed".into());
        }
        if info.mode == NONE {
            continue;
        }
        // CRTC bounds already account for rotation, but arbitrary transforms and
        // panning can scan out pixels outside those bounds on *another* output.
        let transform = conn.randr_get_crtc_transform(crtc)?;
        let panning = conn.randr_get_panning(crtc)?;
        let matrix = transform.reply()?.current_transform;
        let pan = panning.reply()?;
        if [matrix.matrix11, matrix.matrix22, matrix.matrix33] != [1 << 16; 3]
            || [
                matrix.matrix12,
                matrix.matrix13,
                matrix.matrix21,
                matrix.matrix23,
                matrix.matrix31,
                matrix.matrix32,
            ] != [0; 6]
            || pan.status != randr::SetConfig::SUCCESS
            || pan.width != 0
            || pan.height != 0
        {
            return Err("cannot verify transformed or panning RandR outputs".into());
        }
        // A mirrored CRTC has multiple outputs at the same position. Preserve
        // each ID so bind can reject it rather than treating it as one monitor.
        for id in info.outputs {
            let output = conn
                .randr_get_output_info(id, resources.config_timestamp)?
                .reply()?;
            if output.status != randr::SetConfig::SUCCESS
                || output.connection != randr::Connection::CONNECTED
                || output.crtc != crtc
            {
                return Err("cannot verify active RandR output".into());
            }
            outputs.push(Output {
                id,
                space: Space::X11,
                position: [info.x, info.y].map(i32::from),
                size: [info.width, info.height].map(u32::from),
            });
        }
    }
    Ok(Topology {
        timestamp: resources.timestamp,
        config_timestamp: resources.config_timestamp,
        outputs,
    })
}

fn placed(
    expected: Output,
    current: Output,
    root: x::Window,
    parent: x::Window,
    bounds: &x::GetGeometryReply,
    attrs: &x::GetWindowAttributesReply,
) -> bool {
    current == expected
        && parent == root
        && bounds.root == root
        && bounds.border_width == 0
        && [bounds.x, bounds.y].map(i32::from) == expected.position
        && [bounds.width, bounds.height].map(u32::from) == expected.size
        && attrs.override_redirect
        && attrs.map_state == x::MapState::VIEWABLE
}

struct Surface<'a> {
    conn: &'a RustConnection,
    initial: &'a Topology,
    stream: &'a StreamInfo,
    output: Output,
    window: x::Window,
    buffer: x::Pixmap,
    gc: x::Gcontext,
    width: u16,
    height: u16,
}

impl<'a> Surface<'a> {
    fn new(
        conn: &'a RustConnection,
        initial: &'a Topology,
        stream: &'a StreamInfo,
    ) -> Native<Self> {
        let screen = &conn.setup().roots[0];
        let output = bind(stream, &initial.outputs)?;
        frame::rgba_len(output.size)?;
        let [x, y] = output.position;
        let [width, height] = output.size;
        // X input and image destinations have signed 16-bit coordinates.
        if u32::try_from(x)? + width > u32::from(screen.width_in_pixels).min(32768)
            || u32::try_from(y)? + height > u32::from(screen.height_in_pixels).min(32768)
        {
            return Err("RandR output is outside the addressable root window".into());
        }
        let (width, height) = (u16::try_from(width)?, u16::try_from(height)?);
        let window = conn.generate_id()?;
        let buffer = conn.generate_id()?;
        let gc = conn.generate_id()?;
        let attrs = x::CreateWindowAux::new()
            .override_redirect(1)
            .background_pixel(screen.black_pixel)
            .event_mask(
                EventMask::STRUCTURE_NOTIFY
                    | EventMask::EXPOSURE
                    | EventMask::FOCUS_CHANGE
                    | EventMask::VISIBILITY_CHANGE,
            );
        conn.create_window(
            screen.root_depth,
            window,
            screen.root,
            i16::try_from(x)?,
            i16::try_from(y)?,
            width,
            height,
            0,
            x::WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &attrs,
        )?
        .check()?;
        conn.create_pixmap(screen.root_depth, buffer, window, width, height)?
            .check()?;
        conn.create_gc(gc, buffer, &x::CreateGCAux::new())?
            .check()?;
        conn.grab_server()?.check()?;
        initial.before_map(&topology(conn)?, conn.poll_for_event()?.as_ref())?;
        conn.map_window(window)?.check()?;
        conn.ungrab_server()?.check()?;
        let surface = Self {
            conn,
            initial,
            stream,
            output,
            window,
            buffer,
            gc,
            width,
            height,
        };
        surface.verify()?;
        Ok(surface)
    }

    fn verify(&self) -> Native<()> {
        let geometry = self.conn.get_geometry(self.window)?;
        let attrs = self.conn.get_window_attributes(self.window)?;
        let tree = self.conn.query_tree(self.window)?;
        let current = topology(self.conn)?;
        if &current != self.initial
            || !placed(
                self.output,
                bind(self.stream, &current.outputs)?,
                self.conn.setup().roots[0].root,
                tree.reply()?.parent,
                &geometry.reply()?,
                &attrs.reply()?,
            )
        {
            return Err("lost verified display placement".into());
        }
        Ok(())
    }

    fn grab_input(&self) -> Native<x::QueryPointerReply> {
        let conn = self.conn;
        // An empty mask hides the native cursor only for this grab. The HUD
        // crosshair may move independently of the mouse during zoom or nudges.
        let mask = conn.generate_id()?;
        let pen = conn.generate_id()?;
        let cursor = conn.generate_id()?;
        conn.create_pixmap(1, mask, self.window, 1, 1)?.check()?;
        conn.create_gc(pen, mask, &x::CreateGCAux::new().foreground(0))?
            .check()?;
        let dot = x::Rectangle {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        conn.poly_fill_rectangle(mask, pen, &[dot])?.check()?;
        conn.create_cursor(cursor, mask, mask, 0, 0, 0, 0, 0, 0, 0, 0)?
            .check()?;
        let mode = GrabMode::ASYNC;
        let buttons =
            EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE;
        let keys = conn.grab_keyboard(false, self.window, CURRENT_TIME, mode, mode)?;
        let mouse = conn.grab_pointer(
            false,
            self.window,
            buttons,
            mode,
            mode,
            self.window,
            cursor,
            CURRENT_TIME,
        )?;
        if keys.reply()?.status != GrabStatus::SUCCESS
            || mouse.reply()?.status != GrabStatus::SUCCESS
        {
            return Err("could not grab keyboard and pointer for selection".into());
        }
        Ok(conn.query_pointer(self.window)?.reply()?)
    }

    fn upload(&self, pixels: &[u8], input: &mut Input, check_live: Live<'_>) -> Native<()> {
        let limit = self.conn.maximum_request_bytes();
        let depth = self.conn.setup().roots[0].root_depth;
        tiles(pixels, self.width, limit, |x, y, w, h, data| {
            input.poll(self.conn, check_live)?;
            self.conn
                .put_image(
                    x::ImageFormat::Z_PIXMAP,
                    self.buffer,
                    self.gc,
                    w,
                    h,
                    x,
                    y,
                    0,
                    depth,
                    data,
                )?
                .check()?;
            Ok(())
        })
    }

    fn prove(
        &self,
        input: &mut Input,
        check_live: Live<'_>,
        proof: &super::Proof,
        order: &WireOrder,
        buffer: &mut tiny_skia::Pixmap,
    ) -> Native<()> {
        check_live()?;
        self.verify()?;
        proof.paint(&mut buffer.as_mut())?;
        order.convert(buffer.data_mut());
        self.upload(buffer.data(), input, check_live)?;
        self.present(input, check_live, Some(&|| proof.arm()))?;

        // Only the neutral grid is visible. Do not start the renderer or pass
        // any frame pixels to the X server until this exact stream saw it.
        loop {
            let drained = input.poll(self.conn, check_live)?;
            if proof.confirmed()? {
                self.verify()?;
                check_live()?;
                return Ok(());
            }
            if drained {
                thread::sleep(Duration::from_millis(15));
            }
        }
    }

    fn present(
        &self,
        input: &mut Input,
        check_live: Live<'_>,
        arm_challenge: Option<&dyn Fn()>,
    ) -> Native<Option<Region>> {
        // Only local, nonblocking authority checks are allowed inside the grab.
        // Any failure exits the dedicated connection, releasing all grabs.
        self.conn.grab_server()?.check()?;
        self.verify()?;
        let drained = input.poll(self.conn, check_live)?;
        if !drained {
            // Never blit or accept a drag ahead of pending loss notifications.
            // A deferred challenge would never be armed, so do not poll it.
            if arm_challenge.is_some() {
                return Err("cannot verify X11 placement with pending events".into());
            }
            input.dirty = true;
        } else if input.selected.is_some() {
            self.conn.destroy_window(self.window)?.check()?;
        } else {
            input.publish(check_live, arm_challenge, || {
                self.conn
                    .copy_area(
                        self.buffer,
                        self.window,
                        self.gc,
                        0,
                        0,
                        0,
                        0,
                        self.width,
                        self.height,
                    )?
                    .check()?;
                Ok(())
            })?;
        }
        self.conn.ungrab_server()?.check()?;
        Ok(if drained { input.selected } else { None })
    }
}

// PutImage's 24-byte header grows by a word for BIG-REQUESTS. Pack whole
// scanlines where possible; if even a single row won't fit, split it in X.
fn tiles(
    pixels: &[u8],
    width: u16,
    limit: usize,
    mut send: impl FnMut(i16, i16, u16, u16, &[u8]) -> Native<()>,
) -> Native<()> {
    let header = if limit > usize::from(u16::MAX) * 4 {
        28
    } else {
        24
    };
    let capacity = limit.saturating_sub(header) / 4;
    if capacity == 0 {
        return Err("X11 image request limit is too small".into());
    }
    let stride = usize::from(width);
    let mut offset = 0;
    while offset < pixels.len() / 4 {
        let x = offset % stride;
        let y = offset / stride;
        let w = (stride - x).min(capacity);
        let h = if w == stride {
            (capacity.min(pixels.len() / 4 - offset)) / stride
        } else {
            1
        };
        let end = offset + w * h;
        send(
            i16::try_from(x)?,
            i16::try_from(y)?,
            u16::try_from(w)?,
            u16::try_from(h)?,
            &pixels[offset * 4..end * 4],
        )?;
        offset = end;
    }
    Ok(())
}

struct WireOrder([usize; 4]);

impl WireOrder {
    fn for_root(conn: &RustConnection) -> Native<Self> {
        let setup = conn.setup();
        let screen = &setup.roots[0];
        let format = setup
            .pixmap_formats
            .iter()
            .find(|f| f.depth == screen.root_depth)
            .ok_or("missing X11 pixmap format")?;
        if !matches!(format.depth, 24 | 32)
            || format.bits_per_pixel != 32
            || !matches!(format.scanline_pad, 8 | 16 | 32)
        {
            return Err("X11 overlay needs packed 32-bit TrueColor pixels".into());
        }
        let visual = screen
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == screen.root_visual)
            .ok_or("X11 root visual is missing")?;
        Self::new(visual, setup.image_byte_order)
    }

    fn new(visual: &x::Visualtype, order: x::ImageOrder) -> Native<Self> {
        let mut indices = match (visual.red_mask, visual.green_mask, visual.blue_mask) {
            (0xff_00_00, 0x00_ff_00, 0x00_00_ff) => [2, 1, 0, 3],
            (0x00_00_ff, 0x00_ff_00, 0xff_00_00) => [0, 1, 2, 3],
            _ => return Err("unsupported X11 color masks".into()),
        };
        if visual.class != x::VisualClass::TRUE_COLOR {
            return Err("X11 overlay requires a TrueColor visual".into());
        }
        if order == x::ImageOrder::MSB_FIRST {
            indices.reverse();
        } else if order != x::ImageOrder::LSB_FIRST {
            return Err("unknown X11 byte order".into());
        }
        Ok(Self(indices))
    }

    fn convert(&self, pixels: &mut [u8]) {
        let (pixels, _) = pixels.as_chunks_mut::<4>();
        match self.0 {
            [0, 1, 2, 3] => {}
            [2, 1, 0, 3] => {
                for pixel in pixels {
                    pixel.swap(0, 2);
                }
            }
            _ => {
                for pixel in pixels {
                    *pixel = self.0.map(|i| pixel[i]);
                }
            }
        }
    }
}

fn key(symbol: x::Keysym) -> Option<Key> {
    // X11 KeySyms, not server-dependent physical keycodes.
    Some(match symbol {
        0xff51 | 0x61 | 0x41 => Key::Left,
        0xff52 | 0x77 | 0x57 => Key::Up,
        0xff53 | 0x64 | 0x44 => Key::Right,
        0xff54 | 0x73 | 0x53 => Key::Down,
        0xffe1 | 0xffe2 => Key::Shift,
        0xffe3 | 0xffe4 => Key::Slow,
        0x7a | 0x5a => Key::Zoom,
        0x6c | 0x4c => Key::Lens,
        0xff1b => Key::Escape,
        _ => return None,
    })
}

struct Input {
    selector: Selector,
    keys: [Option<Key>; 256],
    held: [Option<Key>; 256],
    size: [u16; 2],
    pending: Option<XEvent>,
    dirty: bool,
    visible: bool,
    selected: Option<Region>,
}

impl Input {
    fn new(surface: &Surface<'_>, meta: &Meta) -> Native<Self> {
        let conn = surface.conn;
        let first = conn.setup().min_keycode;
        let count = conn
            .setup()
            .max_keycode
            .checked_sub(first)
            .and_then(|span| span.checked_add(1))
            .ok_or("invalid X11 keycode range")?;
        let mapping = conn.get_keyboard_mapping(first, count)?.reply()?;
        let columns = usize::from(mapping.keysyms_per_keycode);
        if columns == 0 || mapping.keysyms.len() != usize::from(count) * columns {
            return Err("invalid X11 keyboard mapping".into());
        }
        let mut keys = [None; 256];
        for (index, row) in mapping.keysyms.chunks_exact(columns).enumerate() {
            keys[usize::from(first) + index] = key(row[0]);
        }
        if !keys.contains(&Some(Key::Escape)) {
            return Err("no Escape key for cancelling X11 selection".into());
        }
        let pointer = surface.grab_input()?;
        let mut selector = Selector::new(meta);
        selector.input(Event::View {
            offset: [0.0; 2],
            units_per_pixel: [0, 1]
                .map(|i| f64::from(surface.output.size[i]) / f64::from(meta.size[i])),
        })?;
        let mut input = Self {
            selector,
            keys,
            held: [None; 256],
            size: [surface.width, surface.height],
            pending: None,
            dirty: true,
            visible: false,
            selected: None,
        };
        input.pointer([pointer.win_x, pointer.win_y])?;
        input.seed(&conn.query_keymap()?.reply()?.keys)?;
        Ok(input)
    }

    fn seed(&mut self, down: &[u8; 32]) -> Native<()> {
        // QueryKeymap is indexed by physical keycode, unlike the aggregate
        // modifier flags from QueryPointer. Do not synthesize toggles or nudges.
        for code in 0..=u8::MAX {
            let index = usize::from(code);
            if down[index / 8] & (1 << (index % 8)) != 0 {
                if matches!(self.keys[index], Some(Key::Shift | Key::Slow | Key::Zoom)) {
                    self.keyboard(code, true)?;
                } else {
                    self.held[index] = self.keys[index];
                }
            }
        }
        Ok(())
    }

    fn pointer(&mut self, point: [i16; 2]) -> Native<()> {
        // A confined pointer stops at the last pixel, one unit short of the
        // right/bottom boundary. Preserve all interior samples in pixmap units.
        let position = [0, 1].map(|i| {
            if point[i] > 0 && point[i].unsigned_abs() + 1 == self.size[i] {
                f64::from(self.size[i])
            } else {
                f64::from(point[i])
            }
        });
        self.selector.input(Event::Pointer(position))?;
        self.dirty = true;
        Ok(())
    }

    fn publish(
        &mut self,
        check_live: Live<'_>,
        arm_challenge: Option<&dyn Fn()>,
        copy: impl FnOnce() -> Native<()>,
    ) -> Native<()> {
        // The server grab or placement queries may have waited out our consent.
        check_live()?;
        if let Some(arm) = arm_challenge {
            // A single changed frame can arrive before the checked blit returns.
            arm();
        }
        copy()?;
        self.visible = arm_challenge.is_none();
        Ok(())
    }

    fn keyboard(&mut self, code: u8, pressed: bool) -> Native<()> {
        let index = usize::from(code);
        let Some(key) = self.keys[index] else {
            return Ok(());
        };
        if pressed && self.held[index].is_some() {
            return Ok(());
        }
        self.held[index] = pressed.then_some(key);
        if pressed || !self.held.contains(&Some(key)) {
            self.selector.input(Event::Key { key, pressed })?;
            self.dirty = true;
        }
        Ok(())
    }

    fn poll(&mut self, conn: &RustConnection, check_live: Live<'_>) -> Native<bool> {
        self.batch(check_live, |sync| {
            if sync {
                conn.get_input_focus()?.reply()?;
            }
            Ok(conn.poll_for_event()?)
        })
    }

    // Return false if the queue needs another turn. Retain the lookahead so a
    // batch boundary cannot discard a button, release or placement-loss event.
    fn batch(
        &mut self,
        check_live: Live<'_>,
        mut read: impl FnMut(bool) -> Native<Option<XEvent>>,
    ) -> Native<bool> {
        check_live()?;
        let mut next = match self.pending.take() {
            Some(event) => Some(event),
            None => read(false)?,
        };
        for _ in 0..128 {
            let Some(event) = next.take() else { break };
            next = read(false)?;
            if event.sent_event() {
                continue;
            }
            match event {
                XEvent::Error(error) => return Err(format!("X11 error: {error:?}").into()),
                XEvent::VisibilityNotify(e) if e.state != x::Visibility::UNOBSCURED => {
                    return Err("X11 overlay became obscured".into());
                }
                XEvent::RandrNotify(_)
                | XEvent::RandrScreenChangeNotify(_)
                | XEvent::ConfigureNotify(_)
                | XEvent::ReparentNotify(_)
                | XEvent::GravityNotify(_)
                | XEvent::UnmapNotify(_)
                | XEvent::DestroyNotify(_)
                | XEvent::FocusOut(_)
                | XEvent::MappingNotify(_) => {
                    self.selector.input(Event::MappingLost)?;
                }
                _ if self.selected.is_some() => {}
                XEvent::KeyPress(e) => self.keyboard(e.detail, true)?,
                XEvent::KeyRelease(e) => {
                    // Core X autorepeat emits release/press with identical timestamps.
                    // A round trip separates a split pair from an actual key-up.
                    if next.is_none() {
                        next = read(true)?;
                    }
                    if matches!(&next, Some(XEvent::KeyPress(p))
                        if p.time == e.time && p.detail == e.detail && p.response_type & 0x80 == 0)
                    {
                        next = read(false)?;
                    } else {
                        self.keyboard(e.detail, false)?;
                    }
                }
                XEvent::MotionNotify(e) => self.pointer([e.event_x, e.event_y])?,
                XEvent::ButtonPress(e) | XEvent::ButtonRelease(e)
                    if self.visible && e.detail == 1 =>
                {
                    self.pointer([e.event_x, e.event_y])?;
                    let button = if e.response_type == x::BUTTON_PRESS_EVENT {
                        Event::Down
                    } else {
                        Event::Up
                    };
                    self.selected = self.selector.input(button)?;
                }
                XEvent::Expose(_) => self.dirty = true,
                _ => {}
            }
        }
        self.pending = next;
        check_live()?;
        Ok(self.pending.is_none())
    }
}

fn select(
    watch: Watch,
    stream: &StreamInfo,
    meta: &Meta,
    image: &SourceImage,
    check_live: Live<'_>,
    proof: &super::Proof,
) -> Native<Region> {
    thread::scope(|scope| {
        check_live()?;
        // Keep the connection inside this closure: on loss it closes the
        // window and drops the grabs *before* scope joins a slow HUD render.
        let Watch { conn, initial } = watch;
        let order = WireOrder::for_root(&conn)?;
        let surface = Surface::new(&conn, &initial, stream)?;
        let [width, height] = surface.output.size;
        let mut buffer = tiny_skia::Pixmap::new(width, height).ok_or("invalid overlay size")?;
        let mut input = Input::new(&surface, meta)?;
        surface.prove(&mut input, check_live, proof, &order, &mut buffer)?;

        // One borrowed frame and one reusable HUD buffer. Only the small
        // selector state is snapshotted; X events and consent stay on this thread.
        let (render, jobs) = mpsc::sync_channel::<(Selector, tiny_skia::Pixmap)>(1);
        let (ready, frames) = mpsc::sync_channel(1);
        let _renderer = thread::Builder::new().spawn_scoped(scope, move || {
            while let Ok((selector, mut pixels)) = jobs.recv() {
                let drawn = hud::draw(&mut pixels.as_mut(), image, &selector);
                let result = drawn.map(|()| {
                    order.convert(pixels.data_mut());
                    pixels
                });
                if ready.send(result).is_err() {
                    break;
                }
            }
        })?;

        loop {
            if !input.poll(&conn, check_live)? {
                continue;
            }
            if !input.dirty {
                thread::sleep(Duration::from_millis(16));
                continue;
            }
            input.dirty = false;
            if input.selected.is_none() {
                render
                    .send((input.selector.clone(), buffer))
                    .map_err(|_| "HUD renderer stopped")?;
                buffer = loop {
                    match frames.recv_timeout(Duration::from_millis(8)) {
                        Ok(result) => break result?,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            input.poll(&conn, check_live)?;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => {
                            return Err("HUD renderer stopped".into());
                        }
                    }
                };
                if input.selected.is_none() {
                    surface.upload(buffer.data(), &mut input, check_live)?;
                }
            }
            check_live()?;
            if let Some(region) = surface.present(&mut input, check_live, None)? {
                check_live()?;
                return Ok(region);
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preconsent_watch_rejects_transient_and_identically_sized_replacements() -> Native<()> {
        let layout = |id| Topology {
            timestamp: 7,
            config_timestamp: 9,
            outputs: vec![Output {
                id,
                space: Space::X11,
                position: [0, 0],
                size: [100, 80],
            }],
        };
        let before = layout(4);
        before.before_map(&layout(4), None)?;
        assert!(before.before_map(&layout(5), None).is_err());
        let mut reconfigured = layout(4);
        reconfigured.config_timestamp += 1;
        assert!(before.before_map(&reconfigured, None).is_err());
        let notice = XEvent::RandrScreenChangeNotify(randr::ScreenChangeNotifyEvent::default());
        assert!(before.before_map(&layout(4), Some(&notice)).is_err());
        Ok(())
    }

    #[test]
    fn replacement_output_and_moved_or_hidden_preview_lose_placement() {
        let target = Output {
            id: 9,
            space: Space::X11,
            position: [120, 0],
            size: [100, 80],
        };
        let mut bounds = x::GetGeometryReply {
            root: 3,
            x: 120,
            width: 100,
            height: 80,
            ..Default::default()
        };
        let mut attributes = x::GetWindowAttributesReply {
            override_redirect: true,
            map_state: x::MapState::VIEWABLE,
            ..Default::default()
        };
        let matches = |current,
                       parent,
                       bounds: &x::GetGeometryReply,
                       attributes: &x::GetWindowAttributesReply| {
            placed(target, current, 3, parent, bounds, attributes)
        };
        assert!(matches(target, 3, &bounds, &attributes));
        assert!(!matches(
            Output { id: 10, ..target },
            3,
            &bounds,
            &attributes
        ));
        assert!(!matches(target, 8, &bounds, &attributes));
        bounds.x -= 1;
        assert!(!matches(target, 3, &bounds, &attributes));
        bounds.x += 1;
        attributes.map_state = x::MapState::UNVIEWABLE;
        assert!(!matches(target, 3, &bounds, &attributes));
    }

    #[test]
    fn upload_never_crosses_scanlines_in_a_partial_width_request() -> Native<()> {
        let pixels: Vec<_> = (0_u8..32).collect();
        let mut regions = Vec::new();
        tiles(&pixels, 4, 36, |x, y, w, h, data| {
            regions.push((x, y, w, h, data[0], data.len()));
            Ok(())
        })?;
        assert_eq!(
            regions,
            [
                (0, 0, 3, 1, 0, 12),
                (3, 0, 1, 1, 12, 4),
                (0, 1, 3, 1, 16, 12),
                (3, 1, 1, 1, 28, 4)
            ]
        );
        regions.clear();
        tiles(&pixels, 4, 56, |x, y, w, h, data| {
            regions.push((x, y, w, h, data[0], data.len()));
            Ok(())
        })?;
        assert_eq!(regions, [(0, 0, 4, 2, 0, 32)]);
        Ok(())
    }

    fn test_input() -> Native<Input> {
        let mut selector = Selector::new(&Meta {
            size: [200, 200],
            rotation: crate::capture::Rotation::R0,
            number: None,
            stable_id: None,
            scale: None,
        });
        selector.input(Event::View {
            offset: [0.0; 2],
            units_per_pixel: [0.5; 2],
        })?;
        selector.input(Event::Pointer([0.0; 2]))?;
        let mut keys = [None; 256];
        keys[10] = key(0x64); // D
        keys[11] = key(0xffe1);
        keys[12] = key(0xffe2);
        keys[13] = key(0xffe3);
        keys[14] = key(0xffe4);
        keys[15] = key(0x7a);
        Ok(Input {
            selector,
            keys,
            held: [None; 256],
            size: [100, 100],
            pending: None,
            dirty: false,
            visible: true,
            selected: None,
        })
    }

    #[test]
    fn revoked_after_placement_prevents_the_blit() -> Native<()> {
        let mut input = test_input()?;
        input.visible = false;
        let revoked = std::cell::Cell::new(false);
        let live = || {
            if revoked.get() {
                Err("revoked".to_owned())
            } else {
                Ok(())
            }
        };
        live()?;
        // Consent is lost while waiting for the server grab/geometry replies.
        revoked.set(true);
        let mut displayed = [0; 4];
        let result = input.publish(&live, None, || {
            displayed = [230, 17, 74, 255];
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(displayed, [0; 4]);
        assert!(!input.visible);
        Ok(())
    }

    #[test]
    fn challenge_is_armed_for_first_blit_but_cannot_accept_a_drag() -> Native<()> {
        fn drag(input: &mut Input) -> Native<()> {
            let mut events = [
                XEvent::ButtonPress(x::ButtonPressEvent {
                    response_type: x::BUTTON_PRESS_EVENT,
                    detail: 1,
                    event_x: 2,
                    event_y: 3,
                    ..Default::default()
                }),
                XEvent::ButtonRelease(x::ButtonReleaseEvent {
                    response_type: x::BUTTON_RELEASE_EVENT,
                    detail: 1,
                    event_x: 7,
                    event_y: 8,
                    ..Default::default()
                }),
            ]
            .into_iter();
            input.batch(&|| Ok(()), |_| Ok(events.next()))?;
            Ok(())
        }

        let mut input = test_input()?;
        input.visible = false;
        let armed = std::cell::Cell::new(false);
        let live = || Ok(());
        let mut first_frame_seen = false;
        input.publish(&live, Some(&|| armed.set(true)), || {
            first_frame_seen = armed.get();
            Ok(())
        })?;
        assert!(first_frame_seen);
        drag(&mut input)?;
        assert_eq!(input.selected, None);

        input.publish(&live, None, || Ok(()))?;
        drag(&mut input)?;
        assert_eq!(input.selected, Some([4, 6, 10, 10]));
        Ok(())
    }

    #[test]
    fn sustained_motion_yields_to_revocation_before_the_queue_empties() -> Native<()> {
        let mut input = test_input()?;
        let revoked = std::cell::Cell::new(false);
        let live = || {
            if revoked.get() {
                Err("revoked".to_owned())
            } else {
                Ok(())
            }
        };
        let mut remaining = 10_000;
        let result = input.batch(&live, |_| {
            if remaining == 0 {
                return Ok(None);
            }
            remaining -= 1;
            revoked.set(true);
            Ok(Some(XEvent::MotionNotify(x::MotionNotifyEvent {
                response_type: x::MOTION_NOTIFY_EVENT,
                event_x: 2,
                event_y: 3,
                ..Default::default()
            })))
        });
        assert!(result.is_err());
        assert!(remaining > 0);
        assert_eq!(input.selector.cursor(), [4, 6]);
        Ok(())
    }

    #[test]
    fn initially_held_shift_control_and_zoom_preserve_physical_keys() -> Native<()> {
        let mut input = test_input()?;
        let mut down = [0; 32];
        down[1] = 0b1111_1000; // both Shifts, both Controls, and Z
        input.seed(&down)?;
        input.keyboard(11, false)?;
        input.keyboard(13, false)?;
        input.selector.input(Event::Down)?;
        input.pointer([40, 60])?;
        // 0.5 overlay units/pixel, 10x zoom, 4x slow: (2, 3) before Shift.
        assert_eq!(input.selector.input(Event::Up)?, Some([0, 0, 2, 2]));
        Ok(())
    }

    #[test]
    fn confinement_allows_reaching_the_last_half_open_boundary() -> Native<()> {
        let mut input = test_input()?;
        input.selector.input(Event::Down)?;
        input.pointer([99, 99])?;
        assert_eq!(input.selector.input(Event::Up)?, Some([0, 0, 200, 200]));
        Ok(())
    }

    #[test]
    fn held_direction_moves_once_and_releasing_one_shift_keeps_square() -> Native<()> {
        let mut input = test_input()?;
        input.selector.input(Event::Down)?;
        input.keyboard(10, true)?;
        input.keyboard(10, true)?;
        assert_eq!(input.selector.cursor(), [1, 0]);
        input.keyboard(11, true)?;
        input.keyboard(12, true)?;
        input.keyboard(11, false)?;
        input.selector.input(Event::Pointer([4.0, 1.5]))?;
        assert_eq!(input.selector.input(Event::Up)?, Some([0, 0, 3, 3]));
        Ok(())
    }

    #[test]
    fn wire_pixels_follow_the_server_not_the_client_byte_order() -> Native<()> {
        let mut visual = x::Visualtype {
            class: x::VisualClass::TRUE_COLOR,
            red_mask: 0xff_00_00,
            green_mask: 0x00_ff_00,
            blue_mask: 0x00_00_ff,
            ..Default::default()
        };
        let rgba = [230, 17, 74, 255];
        let mut little_endian = rgba;
        let mut big_endian = rgba;
        WireOrder::new(&visual, x::ImageOrder::LSB_FIRST)?.convert(&mut little_endian);
        WireOrder::new(&visual, x::ImageOrder::MSB_FIRST)?.convert(&mut big_endian);
        assert_eq!(little_endian, [74, 17, 230, 255]);
        assert_eq!(big_endian, [255, 230, 17, 74]);
        visual.red_mask = 0x3ff0_0000;
        assert!(WireOrder::new(&visual, x::ImageOrder::LSB_FIRST).is_err());
        Ok(())
    }
}
