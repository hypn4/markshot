//! Runtime-only `PipeWire` 0.3 client. Public ABI pinned to `PipeWire` 1.4.9:
//! <https://github.com/PipeWire/pipewire/tree/1.4.9/src/pipewire>
//! `pipewire.h`, `thread-loop.h`, `context.h`, `core.h`, `properties.h`,
//! `stream.h` (v2 events, input direction 0) and `spa/include/spa/utils/hook.h`.
//! Stream rules may put process on a different loop even without `RT_PROCESS`.
//! Callback state is synchronized, with a single immutable negotiated format.
//! Only one owned frame and one terminal error can reach the calling thread.

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::os::fd::{IntoRawFd, OwnedFd};
use std::ptr::null_mut;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, TryRecvError};
use std::time::{Duration, Instant};

use libloading::Library;

use super::pixels::{self, Frozen, PwBuffer, Read, Reading};
use super::{Proof, Region, Result, Shot, spa};

type Handle = *mut c_void;
type Params = *const *const u32;

// spa_hook is caller-owned opaque storage: list link (two pointers),
// spa_callbacks (two pointers), removal function and private pointer.
#[repr(C)]
struct Hook([Handle; 6]);

#[repr(C)]
struct Events {
    version: u32,
    destroy: Option<unsafe extern "C" fn(Handle)>,
    state_changed: Option<unsafe extern "C" fn(Handle, c_int, c_int, *const c_char)>,
    control_info: Option<unsafe extern "C" fn(Handle, u32, Handle)>,
    io_changed: Option<unsafe extern "C" fn(Handle, u32, Handle, u32)>,
    param_changed: Option<unsafe extern "C" fn(Handle, u32, *const u32)>,
    add_buffer: Option<unsafe extern "C" fn(Handle, *mut PwBuffer)>,
    remove_buffer: Option<unsafe extern "C" fn(Handle, *mut PwBuffer)>,
    process: Option<unsafe extern "C" fn(Handle)>,
    drained: Option<unsafe extern "C" fn(Handle)>,
    command: Option<unsafe extern "C" fn(Handle, Handle)>,
    trigger_done: Option<unsafe extern "C" fn(Handle)>,
}

static EVENTS: Events = Events {
    version: 2,
    destroy: None,
    state_changed: Some(state_changed),
    control_info: None,
    io_changed: None,
    param_changed: Some(param_changed),
    add_buffer: None,
    remove_buffer: None,
    process: Some(process),
    drained: None,
    command: None,
    trigger_done: None,
};

macro_rules! client_api {
    ($($name:ident($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+
            _library: Library,
        }

        impl Api {
            fn load() -> Result<Self> {
                // SAFETY: load the versioned system ABI above. All pointers
                // are resolved before pw_init and retained with their library.
                unsafe {
                    let library = Library::new("libpipewire-0.3.so.0")
                        .map_err(|e| format!("PipeWire is unavailable: {e}"))?;
                    Ok(Self {
                        $($name: *library.get::<unsafe extern "C" fn($($arg),*) $(-> $ret)?>(stringify!($name))
                            .map_err(|e| format!("incompatible PipeWire library: {e}"))?,)+
                        _library: library,
                    })
                }
            }
        }
    };
}

client_api! {
    pw_init(*mut c_int, *mut *mut *mut c_char);
    pw_deinit();
    pw_thread_loop_new(*const c_char, Handle) -> Handle;
    pw_thread_loop_get_loop(Handle) -> Handle;
    pw_thread_loop_lock(Handle);
    pw_thread_loop_unlock(Handle);
    pw_thread_loop_start(Handle) -> c_int;
    pw_thread_loop_stop(Handle);
    pw_thread_loop_destroy(Handle);
    pw_context_new(Handle, Handle, usize) -> Handle;
    pw_context_destroy(Handle);
    pw_context_connect_fd(Handle, c_int, Handle, usize) -> Handle;
    pw_core_disconnect(Handle) -> c_int;
    pw_properties_new_string(*const c_char) -> Handle;
    pw_properties_get(Handle, *const c_char) -> *const c_char;
    pw_stream_new(Handle, *const c_char, Handle) -> Handle;
    pw_stream_destroy(Handle);
    pw_stream_add_listener(Handle, *mut Hook, *const Events, Handle);
    pw_stream_connect(Handle, c_int, u32, u32, Params, u32) -> c_int;
    pw_stream_get_properties(Handle) -> Handle;
    pw_stream_update_params(Handle, Params, u32) -> c_int;
    pw_stream_dequeue_buffer(Handle) -> *mut PwBuffer;
    pw_stream_queue_buffer(Handle, *mut PwBuffer) -> c_int;
}

struct Client<'a> {
    api: &'a Api,
    thread: Handle,
    running: bool,
    context: Handle,
    core: Handle,
    stream: Handle,
}

impl Drop for Client<'_> {
    fn drop(&mut self) {
        // SAFETY: stop joins the main thread; stream destruction disconnects
        // its node from the data loop. Listener, state and library outlive
        // both the stream and context. core_disconnect closes the remote FD.
        unsafe {
            if self.running {
                (self.api.pw_thread_loop_stop)(self.thread);
                // Failed setup already holds this lock. Even when the loop
                // is stopped, the public API requires it for object access.
                (self.api.pw_thread_loop_lock)(self.thread);
            }
            if !self.stream.is_null() {
                (self.api.pw_stream_destroy)(self.stream);
            }
            if !self.core.is_null() {
                (self.api.pw_core_disconnect)(self.core);
            }
            if !self.context.is_null() {
                (self.api.pw_context_destroy)(self.context);
            }
            if !self.thread.is_null() {
                (self.api.pw_thread_loop_unlock)(self.thread);
                (self.api.pw_thread_loop_destroy)(self.thread);
            }
            (self.api.pw_deinit)();
        }
    }
}

struct State<'a> {
    api: &'a Api,
    stream: AtomicPtr<c_void>,
    region: Option<Region>,
    delivery: Delivery,
    proof: OnceLock<(u32, Proof)>,
}

struct Delivery {
    format: OnceLock<spa::Format>,
    captured: AtomicBool,
    failed: AtomicBool,
    tx: Sender<Result<Frozen>>,
}

impl Delivery {
    fn new(tx: Sender<Result<Frozen>>) -> Self {
        Self {
            format: OnceLock::new(),
            captured: AtomicBool::new(false),
            failed: AtomicBool::new(false),
            tx,
        }
    }

    fn negotiate(&self, format: spa::Format) -> bool {
        if self.format.set(format).is_err() {
            self.fail("PipeWire stream format changed");
            return false;
        }
        true
    }

    fn fail(&self, why: impl Into<String>) {
        if !self.failed.swap(true, Ordering::AcqRel) {
            let _ = self.tx.send(Err(why.into()));
        }
    }
}

unsafe extern "C" fn state_changed(data: Handle, _: c_int, state: c_int, _: *const c_char) {
    // SAFETY: shared callback state outlives the stream.
    let s = unsafe { &*data.cast::<State<'_>>() };
    if state <= 0 || (s.delivery.captured.load(Ordering::Acquire) && state != 3) {
        s.delivery.fail("PipeWire stream closed or changed");
    }
}

unsafe extern "C" fn param_changed(data: Handle, id: u32, pod: *const u32) {
    if id != spa::FORMAT {
        return;
    }
    // SAFETY: state and format POD remain valid for this callback.
    let s = unsafe { &*data.cast::<State<'_>>() };
    if pod.is_null() {
        if s.delivery.format.get().is_some() {
            s.delivery.fail("PipeWire stream format cleared");
        }
        return;
    }
    if s.delivery.failed.load(Ordering::Acquire) {
        return;
    }
    // SAFETY: PipeWire supplies the complete POD for the duration of this call.
    match unsafe { spa::format(pod) } {
        Err(reason) => s.delivery.fail(reason),
        Ok(format) => {
            if !s.delivery.negotiate(format) {
                return;
            }
            let stream = s.stream.load(Ordering::Acquire);
            let params = [
                spa::BUFFERS.ptr(),
                spa::METADATA[0].ptr(),
                spa::METADATA[1].ptr(),
                spa::METADATA[2].ptr(),
            ];
            // SAFETY: static aligned PODs; update_params consumes the array synchronously.
            if unsafe { (s.api.pw_stream_update_params)(stream, params.as_ptr(), 4) } < 0 {
                s.delivery.fail("PipeWire buffer negotiation failed");
            }
        }
    }
}

unsafe extern "C" fn process(data: Handle) {
    // SAFETY: the stream handle and shared state stay alive until teardown.
    let s = unsafe { &*data.cast::<State<'_>>() };
    let delivery = &s.delivery;
    let stream = s.stream.load(Ordering::Acquire);
    let buffer = unsafe { (s.api.pw_stream_dequeue_buffer)(stream) };
    if buffer.is_null() {
        return;
    }
    // Reserve the single copy before touching pixels. Empty metadata-only
    // updates release the reservation. Afterward only the public grid may
    // be sampled, and only between arming and confirmation.
    let proof = s.proof.get().filter(|(_, proof)| proof.pending());
    let action = if delivery.failed.load(Ordering::Acquire) {
        None
    } else if let Some((transform, proof)) = proof {
        Some(Read::Probe(proof, *transform))
    } else if delivery
        .captured
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        Some(Read::Freeze(s.region))
    } else {
        None
    };
    let freezing = matches!(action, Some(Read::Freeze(_)));
    let result = match (action, delivery.format.get()) {
        (None, _) => Ok(Reading::Skip),
        (Some(action), Some(&format)) => {
            // SAFETY: buffer ownership was just transferred to this callback.
            unsafe { pixels::read(buffer, format, action) }
        }
        (Some(_), None) => Err("PipeWire sent pixels before video negotiation".into()),
    };
    // SAFETY: release once, including on malformed input. No references to
    // the buffer escape. Only signal success after returning it to the stream.
    if unsafe { (s.api.pw_stream_queue_buffer)(stream, buffer) } < 0 {
        delivery.fail("PipeWire buffer release failed");
        return;
    }
    match result {
        Ok(Reading::Frozen(frame)) => {
            let _ = delivery.tx.send(Ok(frame));
        }
        Ok(Reading::Confirmed) => {
            if let Some((_, proof)) = proof {
                proof.accept();
            }
        }
        Ok(Reading::Skip) if freezing => delivery.captured.store(false, Ordering::Release),
        Ok(Reading::Skip) => {}
        Err(reason) => delivery.fail(reason),
    }
}

fn required(handle: Handle, name: &str) -> Result<Handle> {
    if handle.is_null() {
        Err(format!("could not create PipeWire {name}"))
    } else {
        Ok(handle)
    }
}

const LOST: &str = "PipeWire stream is no longer available";
const AUTOCONNECT: u32 = 1;
const MAP_BUFFERS: u32 = 1 << 2;
const NO_CONVERT: u32 = 1 << 5;
const DONT_RECONNECT: u32 = 1 << 7;

impl Client<'_> {
    /// SAFETY: `hook` and `state` must outlive the client. The hook belongs
    /// exclusively to `PipeWire` while the stream is registered.
    unsafe fn start(
        &mut self,
        fd: OwnedFd,
        node: u32,
        serial: Option<u64>,
        hook: *mut Hook,
        state: &State<'_>,
    ) -> Result<()> {
        let api = self.api;
        let name = c"markshot".as_ptr();
        // SAFETY: the loop is not running yet. Each successful allocation goes
        // immediately into the guard; connect_fd takes the FD even on error.
        unsafe {
            self.thread = required((api.pw_thread_loop_new)(name, null_mut()), "loop")?;
            (api.pw_thread_loop_lock)(self.thread);
            let main = required((api.pw_thread_loop_get_loop)(self.thread), "main loop")?;
            self.context = required((api.pw_context_new)(main, null_mut(), 0), "context")?;
            self.core = required(
                (api.pw_context_connect_fd)(self.context, fd.into_raw_fd(), null_mut(), 0),
                "portal connection",
            )?;
            // Portal v6 serials cannot be reused. Older portals expose only
            // the single approved node on this restricted remote.
            let (key, target, id) = if let Some(serial) = serial {
                (c"target.object", serial.to_string(), u32::MAX)
            } else {
                (c"node.target", node.to_string(), node)
            };
            let settings = CString::new(format!(
                "media.type=Video media.category=Capture media.role=Screen \
                 node.dont-fallback=true node.dont-reconnect=true {}={target}",
                key.to_string_lossy()
            ))
            .map_err(|_| "invalid PipeWire target")?;
            let props = required(
                (api.pw_properties_new_string)(settings.as_ptr()),
                "properties",
            )?;
            // pw_stream_new consumes props even on failure.
            self.stream = required((api.pw_stream_new)(self.core, name, props), "stream")?;
            state.stream.store(self.stream, Ordering::Release);
            let data = std::ptr::from_ref(state).cast_mut().cast();
            (api.pw_stream_add_listener)(self.stream, hook, &raw const EVENTS, data);
            let flags = AUTOCONNECT | MAP_BUFFERS | NO_CONVERT | DONT_RECONNECT;
            if (api.pw_stream_connect)(self.stream, 0, id, flags, &spa::OFFER.ptr(), 1) < 0 {
                return Err("could not connect the approved PipeWire stream".into());
            }
            // PipeWire applies stream.rules and environment overrides during
            // connect. Refuse redirection before starting the loop.
            let props = required(
                (api.pw_stream_get_properties)(self.stream),
                "stream properties",
            )?;
            let actual = (api.pw_properties_get)(props, key.as_ptr());
            let other = if serial.is_some() {
                c"node.target"
            } else {
                c"target.object"
            };
            if actual.is_null()
                || CStr::from_ptr(actual).to_bytes() != target.as_bytes()
                || !(api.pw_properties_get)(props, other.as_ptr()).is_null()
            {
                return Err("PipeWire stream target was overridden".into());
            }
            if (api.pw_thread_loop_start)(self.thread) < 0 {
                return Err("could not start the PipeWire loop".into());
            }
            self.running = true;
            (api.pw_thread_loop_unlock)(self.thread);
        }
        Ok(())
    }
}

pub(super) fn capture(
    fd: OwnedFd,
    node: u32,
    serial: Option<u64>,
    region: Option<Region>,
    authorized: &dyn Fn() -> Result<()>,
    finish: impl FnOnce(Frozen, &dyn Fn() -> Result<()>, Option<&Proof>) -> Result<Shot>,
) -> Result<Shot> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let api = Api::load()?;
    let (tx, rx) = mpsc::channel();
    let state = State {
        api: &api,
        stream: AtomicPtr::new(null_mut()),
        region,
        delivery: Delivery::new(tx),
        proof: OnceLock::new(),
    };
    let mut hook = Hook([null_mut(); 6]);
    // SAFETY: this standalone invocation owns one initialization. Declare
    // client last so partial setup, errors and success all stop callbacks
    // before the state, hook or library are released.
    unsafe { (api.pw_init)(null_mut(), null_mut()) };
    let mut client = Client {
        api: &api,
        thread: null_mut(),
        running: false,
        context: null_mut(),
        core: null_mut(),
        stream: null_mut(),
    };
    // SAFETY: hook and shared state stay on this stack until the guard
    // stops callbacks. The caller only receives owned values.
    unsafe { client.start(fd, node, serial, &raw mut hook, &state)? };
    let frozen = loop {
        authorized()?;
        if Instant::now() >= deadline {
            return Err("timed out waiting for a cursor-free SDR PipeWire frame".into());
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok(frame) => break frame?,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Err(LOST.into()),
        }
    };
    let check_live = || {
        authorized()?;
        match rx.try_recv() {
            Err(TryRecvError::Empty) if !state.delivery.failed.load(Ordering::Acquire) => Ok(()),
            Ok(Err(reason)) => Err(reason),
            _ => Err(LOST.into()),
        }
    };
    check_live()?;
    let proof = if region.is_none() {
        let challenge = Proof::new()?;
        let (_, proof) = state.proof.get_or_init(|| (frozen.transform, challenge));
        Some(proof)
    } else {
        None
    };
    let shot = finish(frozen, &check_live, proof)?;
    check_live()?;
    Ok(shot)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renegotiation_invalidates_the_original_format() {
        let (tx, rx) = mpsc::channel();
        let delivery = Delivery::new(tx);
        let format = spa::Format {
            size: [1, 1],
            pixel: spa::BGRX,
        };
        assert!(delivery.negotiate(format));
        // Never let a concurrent data callback use a replacement format
        // against the memory of an earlier frame.
        assert!(!delivery.negotiate(spa::Format {
            size: [2, 1],
            ..format
        }));
        assert_eq!(delivery.format.get(), Some(&format));
        assert!(matches!(rx.try_recv(), Ok(Err(_))));
    }
}
