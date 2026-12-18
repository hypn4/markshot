//! One `ScreenCaptureKit` still. Only the interactive path creates an application or window.
mod kit;
mod overlay;
mod pixels;

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use objc2::MainThreadMarker;
use objc2::rc::{Retained, autoreleasepool};
use objc2_app_kit::{NSEvent, NSScreen};
use objc2_core_foundation::{CFRetained, CFUUID};
use objc2_core_graphics::{
    CGDisplayBounds, CGDisplayChangeSummaryFlags, CGDisplayIsActive, CGDisplayIsAsleep,
    CGDisplayIsBuiltin, CGDisplayIsInMirrorSet, CGDisplayRegisterReconfigurationCallback,
    CGDisplayRemoveReconfigurationCallback, CGDisplayRotation, CGDisplaySerialNumber, CGError,
    CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess,
};
use objc2_foundation::{NSNumber, NSRect, NSSize, ns_string};

use super::{Display, Meta, Mode, Record, Request, Result, Rotation, Shot, frame, target};

const DENIED: &str = "screen recording permission denied; enable it in System Settings";
const LOST: &str = "display lost or configuration changed";

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Capture,
    Request,
}

fn permission(req: &Request, approved: bool) -> Result<Action> {
    if approved {
        Ok(Action::Capture)
    } else if matches!(req.mode, Mode::Drag) {
        Ok(Action::Request)
    } else {
        Err(DENIED.into())
    }
}

pub(super) fn acquire(req: &Request, saved: Option<&Record>) -> Result<Shot> {
    let mtm = MainThreadMarker::new().ok_or("capture requires the main thread")?;
    if !objc2::available!(macos = 14.0) {
        return Err("capture requires macOS 14 or newer".into());
    }
    autoreleasepool(|_| {
        if permission(req, CGPreflightScreenCaptureAccess())? == Action::Request
            && !(CGRequestScreenCaptureAccess() && CGPreflightScreenCaptureAccess())
        {
            return Err(DENIED.into());
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let watch = Watch::start()?;
        let (binding, target) = resolve(mtm, req, saved, watch.0)?;
        let target::Target { meta, region, .. } = target;
        let [w, h] = meta.size;
        frame::rgba_len(meta.size)?;
        let extent = region.unwrap_or([0, 0, w, h]);
        binding.check()?;
        let still = kit::capture(binding.geometry, deadline)?;
        binding.check()?;
        let image = pixels::extract(&still, meta.size, extent)?;
        drop(still);
        binding.check()?;
        let region = match region {
            Some(region) => region,
            None => overlay::select(mtm, &binding, &meta, &image)?,
        };
        let shot = frame::finish(meta, image, region, extent)?;
        binding.check()?;
        Ok(shot)
    })
}

// A begin-reconfiguration notification invalidates even a subsequently restored
// configuration. No pointer to stack data escapes to WindowServer callbacks.
static GENERATION: AtomicU64 = AtomicU64::new(0);

unsafe extern "C-unwind" fn changed(_: u32, _: CGDisplayChangeSummaryFlags, _: *mut c_void) {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    overlay::hide_on_change();
}

struct Watch(u64);

impl Watch {
    fn start() -> Result<Self> {
        // SAFETY: `changed` has the SDK callback ABI, takes no context and outlives registration.
        let status =
            unsafe { CGDisplayRegisterReconfigurationCallback(Some(changed), ptr::null_mut()) };
        if status != CGError::Success {
            return Err("cannot monitor display changes".into());
        }
        Ok(Self(GENERATION.load(Ordering::SeqCst)))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // SAFETY: remove the exact registration made by start.
        unsafe { CGDisplayRemoveReconfigurationCallback(Some(changed), ptr::null_mut()) };
    }
}

// These ColorSync display identity functions are not in objc2-core-graphics.
#[link(name = "ColorSync", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> Option<NonNull<CFUUID>>;
    fn CGDisplayGetDisplayIDFromUUID(uuid: &CFUUID) -> u32;
}

fn screen_id(screen: &NSScreen) -> Result<u32> {
    screen
        .deviceDescription()
        .objectForKey(ns_string!("NSScreenNumber"))
        .and_then(|n| n.downcast::<NSNumber>().ok())
        .map(|n| n.unsignedIntValue())
        .filter(|&id| id != 0)
        .ok_or_else(|| LOST.into())
}

// Both NSScreen and the SCContentFilter describe the already rotated desktop.
// Never rotate this a second time or substitute the panel's hardware resolution.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn pixel_size(points: NSSize, scale: f64) -> Result<[u32; 2]> {
    let pixels = [points.width * scale, points.height * scale];
    if pixels
        .iter()
        .any(|&n| !(1.0..=f64::from(u32::MAX)).contains(&n) || n.fract() != 0.0)
    {
        return Err("invalid native display pixel geometry".into());
    }
    Ok(pixels.map(|n| n as u32))
}

#[derive(Clone, Copy)]
struct Geometry {
    epoch: u64,
    id: u32,
    bounds: NSRect,
    size: [u32; 2],
    scale: f64,
    degrees: f64,
}

impl Geometry {
    fn current(self) -> bool {
        CGDisplayIsActive(self.id)
            && !CGDisplayIsAsleep(self.id)
            && !CGDisplayIsInMirrorSet(self.id)
            && CGDisplayBounds(self.id) == self.bounds
            && CGDisplayRotation(self.id).to_bits() == self.degrees.to_bits()
            && GENERATION.load(Ordering::SeqCst) == self.epoch
    }
}

struct Binding {
    screen: Retained<NSScreen>,
    frame: NSRect,
    uuid: CFRetained<CFUUID>,
    geometry: Geometry,
}

impl Binding {
    fn check(&self) -> Result<()> {
        // SAFETY: the UUID is retained for the lifetime of the binding.
        let id = unsafe { CGDisplayGetDisplayIDFromUUID(&self.uuid) };
        if id != self.geometry.id
            || self.screen.frame() != self.frame
            || self.screen.backingScaleFactor().to_bits() != self.geometry.scale.to_bits()
            || !self.geometry.current()
        {
            return Err(LOST.into());
        }
        Ok(())
    }
}

fn resolve(
    mtm: MainThreadMarker,
    req: &Request,
    saved: Option<&Record>,
    epoch: u64,
) -> Result<(Binding, target::Target)> {
    let screens = NSScreen::screens(mtm);
    let primary = CGMainDisplayID();
    let primary_height = CGDisplayBounds(primary).size.height;
    let pointer = matches!(req.mode, Mode::Drag).then(NSEvent::mouseLocation);
    let mut displays = Vec::with_capacity(screens.count());
    let mut bindings = Vec::with_capacity(screens.count());
    for index in 0..screens.count() {
        let screen = screens.objectAtIndex(index);
        let id = screen_id(&screen)?;
        let bounds = CGDisplayBounds(id);
        let frame = screen.frame();
        let scale = screen.backingScaleFactor();
        // NSWindow uses bottom-left desktop coordinates; Quartz starts at
        // the top left of the primary. Check the origin as well as the size.
        let quartz_frame = NSRect::new(
            objc2_foundation::NSPoint::new(
                frame.origin.x,
                primary_height - frame.origin.y - frame.size.height,
            ),
            frame.size,
        );
        if quartz_frame != bounds || !scale.is_finite() || scale <= 0.0 {
            return Err(LOST.into());
        }
        let size = pixel_size(frame.size, scale)?;
        let degrees = CGDisplayRotation(id);
        let rotation = match degrees {
            0.0 => Rotation::R0,
            90.0 => Rotation::R90,
            180.0 => Rotation::R180,
            270.0 => Rotation::R270,
            _ => return Err("unsupported display rotation".into()),
        };
        // SAFETY: ColorSync's Create rule transfers a +1 reference on success.
        let uuid =
            unsafe { CFRetained::from_raw(CGDisplayCreateUUIDFromDisplayID(id).ok_or(LOST)?) };
        // A UUID derived from an external display with no serial can identify
        // a port rather than the panel. It is not sufficient for later replay.
        let stable_id = if CGDisplayIsBuiltin(id) || CGDisplaySerialNumber(id) != 0 {
            let name = CFUUID::new_string(None, Some(&uuid)).ok_or(LOST)?;
            Some(format!("macos:{}", *name))
        } else {
            None
        };
        let pointer = pointer.is_some_and(|p| {
            p.x >= frame.origin.x
                && p.x < frame.origin.x + frame.size.width
                && p.y > frame.origin.y
                && p.y <= frame.origin.y + frame.size.height
        });
        // Quartz uses the top-left origin needed for display numbering.
        #[allow(clippy::cast_possible_truncation)]
        let origin = [bounds.origin.x as i32, bounds.origin.y as i32];
        displays.push(Display {
            meta: Meta {
                size,
                rotation,
                stable_id,
                number: None,
                scale: Some(scale),
            },
            primary: primary == id,
            pointer,
            origin,
        });
        bindings.push(Binding {
            screen,
            frame,
            uuid,
            geometry: Geometry {
                epoch,
                id,
                bounds,
                size,
                scale,
                degrees,
            },
        });
    }
    let target = target::resolve(req, &displays, saved)?;
    let binding = bindings.swap_remove(target.index);
    if bindings
        .iter()
        .any(|b| b.geometry.id == binding.geometry.id)
    {
        return Err("ambiguous display identity".into());
    }
    Ok((binding, target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_denial() -> Result<()> {
        let drag = Request {
            mode: Mode::Drag,
            display: None,
            allow_prompt: false,
        };
        let coordinates = Request {
            mode: Mode::Region([0, 0, 1, 1]),
            ..drag
        };
        let repeat = Request {
            mode: Mode::Repeat,
            ..drag
        };
        assert!(permission(&coordinates, false).is_err());
        assert!(permission(&repeat, false).is_err());
        assert_eq!(permission(&drag, false)?, Action::Request);
        assert_eq!(permission(&repeat, true)?, Action::Capture);
        Ok(())
    }

    #[test]
    fn retina_portrait_is_already_oriented() -> Result<()> {
        let portrait = NSSize::new(900.0, 1440.0);
        assert_eq!(pixel_size(portrait, 2.0)?, [1800, 2880]);
        assert!(pixel_size(NSSize::new(1.25, 2.0), 2.0).is_err());
        Ok(())
    }
}
