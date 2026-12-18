use std::cell::Cell;
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use block2::RcBlock;
use markshot::image_io::SourceImage;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{
    AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, class, define_class, msg_send,
};
use objc2_app_kit::{
    NSApplication, NSApplicationActivationPolicy, NSBackingStoreType, NSBitmapImageRep, NSCursor,
    NSDeviceRGBColorSpace, NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSPanel,
    NSScreenSaverWindowLevel, NSView, NSWindow, NSWindowAnimationBehavior,
    NSWindowCollectionBehavior, NSWindowDelegate, NSWindowStyleMask,
};
use objc2_foundation::{
    NSDate, NSDefaultRunLoopMode, NSNotification, NSObjectProtocol, NSPoint, NSRect, NSSize,
    NSString,
};
use tiny_skia::PixmapMut;

use super::super::{
    Meta, Region, Result, frame, hud,
    selector::{Event, Key, Selector},
};
use super::{Binding, Geometry, LOST, screen_id};

define_class!(
    // SAFETY: main-thread NSPanel subclass. A borderless panel needs to
    // opt into key events without activating the CLI's application.
    #[unsafe(super(NSPanel))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct MarkshotCaptureWindow;

    impl MarkshotCaptureWindow {
        #[unsafe(method(canBecomeKeyWindow))]
        fn can_become_key(&self) -> bool {
            true
        }
    }
);

struct Surface {
    bitmap: Retained<NSBitmapImageRep>,
    geometry: Geometry,
    frame: NSRect,
    ready: Cell<bool>,
    failed: Cell<bool>,
}

impl Surface {
    fn placed(&self, window: &NSWindow) -> bool {
        window.isKeyWindow()
            && window.isVisible()
            && window.isOnActiveSpace()
            && window.frame() == self.frame
            && window.backingScaleFactor().to_bits() == self.geometry.scale.to_bits()
            && window.screen().is_some_and(|screen| {
                screen.frame() == self.frame && screen_id(&screen) == Ok(self.geometry.id)
            })
            && self.geometry.current()
    }
}

define_class!(
    // SAFETY: NSView and all its ivars are accessed only on the main thread.
    // drawRect: has NSView's CGRect argument and void return.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Surface]
    struct MarkshotCaptureView;

    // SAFETY: NSView implements NSObjectProtocol. The delegate observes only
    // this overlay; all callbacks take a single NSNotification on the main thread.
    unsafe impl NSObjectProtocol for MarkshotCaptureView {}

    unsafe impl NSWindowDelegate for MarkshotCaptureView {
        #[unsafe(method(windowDidMove:))]
        fn moved(&self, _: &NSNotification) {
            self.invalidate();
        }

        #[unsafe(method(windowDidResize:))]
        fn resized(&self, _: &NSNotification) {
            self.invalidate();
        }

        #[unsafe(method(windowDidChangeScreen:))]
        fn screen_changed(&self, _: &NSNotification) {
            self.invalidate();
        }

        #[unsafe(method(windowDidChangeBackingProperties:))]
        fn backing_changed(&self, _: &NSNotification) {
            self.invalidate();
        }

        #[unsafe(method(windowDidResignKey:))]
        fn lost_focus(&self, _: &NSNotification) {
            self.invalidate();
        }
    }

    impl MarkshotCaptureView {
        #[unsafe(method(drawRect:))]
        fn draw_rect(&self, _: NSRect) {
            let surface = self.ivars();
            if !surface.ready.get() {
                return;
            }
            if let Some(window) = self.window() {
                if surface.placed(&window)
                    && self.bounds().size == surface.frame.size
                    && surface.bitmap.drawInRect(self.bounds())
                {
                    return;
                }
                window.orderOut(None);
            }
            surface.failed.set(true);
        }
    }
);

impl MarkshotCaptureView {
    fn invalidate(&self) {
        self.ivars().failed.set(true);
        hide();
    }
}

thread_local! {
    static VISIBLE: Cell<Option<Retained<MarkshotCaptureWindow>>> = const { Cell::new(None) };
}
static PRESENTING: AtomicBool = AtomicBool::new(false);

fn hide() {
    if let Some(window) = VISIBLE.take() {
        window.orderOut(None);
    }
}

pub(super) fn hide_on_change() {
    if !PRESENTING.load(Ordering::Acquire) {
        return;
    }
    if MainThreadMarker::new().is_some() {
        hide();
    } else {
        // SAFETY: NSOperationQueue copies the void block; no AppKit pointer
        // crosses threads. The generation is already invalid for redraws.
        let block = RcBlock::new(hide);
        unsafe {
            let queue: Retained<AnyObject> = msg_send![class!(NSOperationQueue), mainQueue];
            let _: () = msg_send![&*queue, addOperationWithBlock: &*block];
        }
    }
}

struct Overlay {
    window: Retained<MarkshotCaptureWindow>,
    view: Retained<MarkshotCaptureView>,
}

impl Drop for Overlay {
    fn drop(&mut self) {
        PRESENTING.store(false, Ordering::Release);
        self.view.ivars().ready.set(false);
        self.window.setDelegate(None);
        hide();
        NSCursor::unhide();
        self.window.close();
    }
}

impl Overlay {
    fn open(mtm: MainThreadMarker, binding: &Binding) -> Result<Self> {
        let geometry = binding.geometry;
        let [width, height] = geometry.size;
        let len = frame::rgba_len(geometry.size)?;
        let width = isize::try_from(width).map_err(|_| "selection surface is too wide")?;
        let height = isize::try_from(height).map_err(|_| "selection surface is too tall")?;
        let row = width.checked_mul(4).ok_or("selection row is too wide")?;
        // SAFETY: null planes ask AppKit to allocate and own a packed, non-planar
        // premultiplied RGBA8 surface. It is separate from the immutable still.
        let bitmap = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                ptr::null_mut(), width, height, 8, 4, true,
                false, NSDeviceRGBColorSpace, row, 32,
            )
        }
        .ok_or("cannot allocate selection surface")?;
        let data = bitmap.bitmapData();
        if bitmap.bytesPerRow() != row || data.is_null() {
            return Err("unsupported selection surface layout".into());
        }
        // SAFETY: initialize the full buffer before constructing Rust slices.
        unsafe { data.write_bytes(0, len) };

        let frame = binding.frame;
        let local = NSRect::new(NSPoint::default(), frame.size);
        let surface = Surface {
            bitmap,
            geometry,
            frame,
            ready: Cell::new(false),
            failed: Cell::new(false),
        };
        let view = MarkshotCaptureView::alloc(mtm).set_ivars(surface);
        // SAFETY: designated NSView initializer for our subclass.
        let view: Retained<MarkshotCaptureView> =
            unsafe { msg_send![super(view), initWithFrame: local] };
        let window = MarkshotCaptureWindow::alloc(mtm).set_ivars(());
        // SAFETY: NSWindow's screen-specific initializer expects local points.
        // Disable auto-release on close; the Overlay owns the window.
        let window: Retained<MarkshotCaptureWindow> = unsafe {
            msg_send![super(window),
                initWithContentRect: local,
                styleMask: NSWindowStyleMask::Borderless | NSWindowStyleMask::NonactivatingPanel,
                backing: NSBackingStoreType::Buffered,
                defer: false,
                screen: &*binding.screen
            ]
        };
        unsafe { window.setReleasedWhenClosed(false) };
        window.setAlphaValue(0.0);
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
        window.setHasShadow(false);
        window.setMovable(false);
        window.setHidesOnDeactivate(false);
        window.setAcceptsMouseMovedEvents(true);
        window.setLevel(NSScreenSaverWindowLevel);
        window.setCollectionBehavior(
            NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::FullScreenAuxiliary,
        );
        window.setContentView(Some(&view));
        window.setFrame_display(frame, false);
        NSCursor::hide();
        VISIBLE.set(Some(window.clone()));
        PRESENTING.store(true, Ordering::Release);
        window.makeKeyAndOrderFront(None);
        Ok(Self { window, view })
    }

    fn check(&self, binding: &Binding) -> Result<()> {
        let surface = self.view.ivars();
        if surface.failed.get()
            || !surface.placed(&self.window)
            || self.view.bounds().size != binding.frame.size
            || binding.check().is_err()
        {
            hide();
            return Err(LOST.into());
        }
        Ok(())
    }

    fn paint(&self, binding: &Binding, image: &SourceImage, selector: &Selector) -> Result<()> {
        let surface = self.view.ivars();
        let len = frame::rgba_len(binding.geometry.size)?;
        // SAFETY: open validated the bitmap layout. This borrow ends before
        // calling AppKit again; the HUD never pumps events or stores the slice.
        let bytes = unsafe { std::slice::from_raw_parts_mut(surface.bitmap.bitmapData(), len) };
        let mut pixmap = PixmapMut::from_bytes(bytes, image.width, image.height)
            .ok_or("invalid selection surface")?;
        hud::draw(&mut pixmap, image, selector)?;
        self.check(binding)?;
        surface.ready.set(true);
        self.view.setNeedsDisplay(true);
        self.view.display();
        self.check(binding)
    }
}

fn pointer(p: NSPoint, points: NSSize, pixels: [u32; 2]) -> [f64; 2] {
    [
        p.x * f64::from(pixels[0]) / points.width,
        (points.height - p.y) * f64::from(pixels[1]) / points.height,
    ]
}

#[derive(Default)]
struct Keyboard {
    held: Vec<(u16, Key)>,
    flags: usize,
}

impl Keyboard {
    fn modifiers(&mut self, selector: &mut Selector, flags: NSEventModifierFlags) -> Result<()> {
        let changed = flags.bits() ^ self.flags;
        for (key, mask) in [
            (Key::Shift, NSEventModifierFlags::Shift),
            (Key::Slow, NSEventModifierFlags::Command),
        ] {
            if changed & mask.bits() != 0 {
                selector.input(Event::Key {
                    key,
                    pressed: flags.contains(mask),
                })?;
            }
        }
        self.flags = flags.bits();
        Ok(())
    }

    fn key(
        &mut self,
        selector: &mut Selector,
        code: u16,
        pressed: bool,
        text: Option<&NSString>,
    ) -> Result<()> {
        let held = self.held.iter().position(|&(c, _)| c == code);
        let key = if pressed {
            let Some(key) = command(code, text) else {
                return Ok(());
            };
            if held.is_some() {
                return Ok(());
            }
            self.held.push((code, key));
            key
        } else if let Some(index) = held {
            // A layout or modifier change must not strand a held command.
            self.held.swap_remove(index).1
        } else {
            return Ok(());
        };
        selector.input(Event::Key { key, pressed })?;
        Ok(())
    }
}

fn command(code: u16, text: Option<&NSString>) -> Option<Key> {
    Some(match code {
        123 => Key::Left,
        124 => Key::Right,
        126 => Key::Up,
        125 => Key::Down,
        53 => Key::Escape,
        _ => {
            let text = text.filter(|s| s.length() == 1)?;
            match u8::try_from(text.characterAtIndex(0))
                .ok()?
                .to_ascii_lowercase()
            {
                b'a' => Key::Left,
                b'd' => Key::Right,
                b'w' => Key::Up,
                b's' => Key::Down,
                b'z' => Key::Zoom,
                b'l' => Key::Lens,
                _ => return None,
            }
        }
    })
}

// Keyboard and modifier events can be windowless. Focus was verified by the
// event loop; only pointer locations require the overlay's window coordinates.
fn routes(kind: NSEventType, window: isize, overlay: isize) -> bool {
    match kind {
        NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged => true,
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::LeftMouseDown
        | NSEventType::LeftMouseUp => window == overlay,
        _ => false,
    }
}

fn next_event(app: &NSApplication) -> Option<Retained<NSEvent>> {
    let until = NSDate::dateWithTimeIntervalSinceNow(1.0 / 60.0);
    // SAFETY: the default mode is a process-lifetime Foundation constant.
    app.nextEventMatchingMask_untilDate_inMode_dequeue(
        NSEventMask::Any,
        Some(&until),
        unsafe { NSDefaultRunLoopMode },
        true,
    )
}

fn input(
    event: &NSEvent,
    keyboard: &mut Keyboard,
    selector: &mut Selector,
    geometry: Geometry,
) -> Result<Option<Region>> {
    let kind = event.r#type();
    keyboard.modifiers(selector, event.modifierFlags())?;
    match kind {
        NSEventType::MouseMoved
        | NSEventType::LeftMouseDragged
        | NSEventType::LeftMouseDown
        | NSEventType::LeftMouseUp => {
            selector.input(Event::Pointer(pointer(
                event.locationInWindow(),
                geometry.bounds.size,
                geometry.size,
            )))?;
            match kind {
                NSEventType::LeftMouseDown => return selector.input(Event::Down),
                NSEventType::LeftMouseUp => return selector.input(Event::Up),
                _ => {}
            }
        }
        NSEventType::KeyDown if !event.isARepeat() => {
            let text = event.charactersIgnoringModifiers();
            keyboard.key(selector, event.keyCode(), true, text.as_deref())?;
        }
        NSEventType::KeyUp => keyboard.key(selector, event.keyCode(), false, None)?,
        _ => {}
    }
    Ok(None)
}

pub(super) fn select(
    mtm: MainThreadMarker,
    binding: &Binding,
    meta: &Meta,
    image: &SourceImage,
) -> Result<Region> {
    let app = NSApplication::sharedApplication(mtm);
    if !app.setActivationPolicy(NSApplicationActivationPolicy::Accessory) {
        return Err("cannot activate selection overlay".into());
    }
    app.finishLaunching();
    binding.check()?;
    let overlay = Overlay::open(mtm, binding)?;
    // The invisible, empty window must actually be placed and accepting input
    // before it can receive even a single pixel from the frozen frame.
    let focus_deadline = Instant::now() + Duration::from_secs(2);
    while !overlay.window.isKeyWindow() {
        binding.check()?;
        if Instant::now() >= focus_deadline {
            return Err("selection overlay did not receive focus".into());
        }
        autoreleasepool(|_| {
            if let Some(event) = next_event(&app) {
                app.sendEvent(&event);
            }
        });
    }
    overlay.check(binding)?;
    overlay
        .window
        .setDelegate(Some(ProtocolObject::from_ref(&*overlay.view)));
    let mut selector = Selector::new(meta);
    selector.input(Event::View {
        offset: [0.0; 2],
        units_per_pixel: [1.0; 2],
    })?;
    // With explicit --display the pointer can be on a different monitor.
    // Leave the crosshair centered until it enters the chosen window.
    let local = overlay.window.mouseLocationOutsideOfEventStream();
    let points = binding.frame.size;
    if (0.0..=points.width).contains(&local.x) && (0.0..=points.height).contains(&local.y) {
        selector.input(Event::Pointer(pointer(local, points, meta.size)))?;
    }
    let mut keyboard = Keyboard::default();
    keyboard.modifiers(&mut selector, NSEvent::modifierFlags_class())?;
    overlay.paint(binding, image, &selector)?;
    overlay.window.setAlphaValue(1.0);
    loop {
        let selected = autoreleasepool(|_| -> Result<Option<Region>> {
            let event = next_event(&app);
            if overlay.check(binding).is_err() {
                selector.input(Event::MappingLost)?;
                return Err(LOST.into());
            }
            let Some(event) = event else { return Ok(None) };
            if !routes(
                event.r#type(),
                event.windowNumber(),
                overlay.window.windowNumber(),
            ) {
                app.sendEvent(&event);
                return Ok(None);
            }
            let visual = |s: &Selector| (s.cursor(), s.region(), s.lens, s.view());
            let before = visual(&selector);
            let region = input(&event, &mut keyboard, &mut selector, binding.geometry)?;
            if region.is_none() && visual(&selector) != before {
                overlay.paint(binding, image, &selector)?;
            }
            Ok(region)
        })?;
        if let Some(region) = selected {
            overlay.check(binding)?;
            return Ok(region);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn selector() -> Result<Selector> {
        let mut selector = Selector::new(&Meta {
            size: [40, 40],
            rotation: crate::capture::Rotation::R0,
            stable_id: None,
            number: None,
            scale: Some(1.0),
        });
        selector.input(Event::View {
            offset: [0.0; 2],
            units_per_pixel: [1.0; 2],
        })?;
        Ok(selector)
    }

    #[test]
    fn windowless_azerty_press_and_layout_switch_release() -> Result<()> {
        use objc2_foundation::ns_string;

        assert!(routes(NSEventType::KeyDown, 0, 42));
        assert!(routes(NSEventType::KeyUp, 0, 42));
        assert!(!routes(NSEventType::LeftMouseDown, 0, 42));
        let mut selector = selector()?;
        let mut keyboard = Keyboard::default();
        keyboard.key(&mut selector, 6, true, Some(ns_string!("W")))?;
        assert_eq!(selector.cursor(), [20, 19]);
        keyboard.key(&mut selector, 13, true, Some(ns_string!("z")))?;
        assert_eq!(
            selector.view()?.units_per_pixel.map(f64::to_bits),
            [10.0_f64.to_bits(); 2]
        );
        keyboard.key(&mut selector, 13, false, Some(ns_string!("w")))?;
        assert_eq!(
            selector.view()?.units_per_pixel.map(f64::to_bits),
            [1.0_f64.to_bits(); 2]
        );
        keyboard.key(&mut selector, 123, true, None)?;
        assert_eq!(selector.cursor(), [19, 19]);
        Ok(())
    }

    #[test]
    fn activation_modifiers_and_windowless_release() -> Result<()> {
        assert!(routes(NSEventType::FlagsChanged, 0, 42));
        let mut selector = selector()?;
        let mut keyboard = Keyboard::default();
        keyboard.modifiers(
            &mut selector,
            NSEventModifierFlags::Command | NSEventModifierFlags::Shift,
        )?;
        selector.input(Event::Pointer([4.0, 4.0]))?;
        selector.input(Event::Down)?;
        selector.input(Event::Pointer([20.0, 12.0]))?;
        assert_eq!(selector.region(), Some([4, 4, 2, 2]));
        // Releasing Shift reveals the unconstrained drag while Cmd remains held.
        keyboard.modifiers(&mut selector, NSEventModifierFlags::Command)?;
        assert_eq!(selector.region(), Some([4, 4, 4, 2]));
        // Compare identical (8, 4) movements at quarter speed and full speed.
        selector.input(Event::Pointer([28.0, 16.0]))?;
        assert_eq!(selector.region(), Some([4, 4, 6, 3]));
        keyboard.modifiers(&mut selector, NSEventModifierFlags::empty())?;
        assert_eq!(selector.region(), Some([4, 4, 6, 3]));
        selector.input(Event::Pointer([36.0, 20.0]))?;
        assert_eq!(selector.input(Event::Up)?, Some([4, 4, 14, 7]));
        Ok(())
    }

    #[test]
    fn local_points_flip_before_scaling() {
        let size = NSSize::new(720.0, 1280.0);
        let point = NSPoint::new(719.5, 1279.5);
        assert_eq!(
            pointer(point, size, [1440, 2560]).map(f64::to_bits),
            [1439.0_f64.to_bits(), 1.0_f64.to_bits()]
        );
    }
}
