//! `ScreenCaptureKit` is optional at process launch, including for non-capture commands.
use std::ptr::NonNull;
use std::sync::mpsc::{self, Sender, TryRecvError};
use std::time::Instant;

use block2::RcBlock;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, sel};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGImage, CGPreflightScreenCaptureAccess};
use objc2_foundation::{
    NSArray, NSBundle, NSDate, NSDefaultRunLoopMode, NSError, NSRect, NSRunLoop, ns_string,
};

use super::{DENIED, Geometry, LOST, Result, pixel_size};

const UNAVAILABLE: &str = "ScreenCaptureKit screenshot API unavailable";
const TIMEOUT: &str = "timed out waiting for a ScreenCaptureKit frame";
type Still = Result<CFRetained<CGImage>>;

#[derive(Clone, Copy)]
struct Kit {
    content: &'static AnyClass,
    filter: &'static AnyClass,
    config: &'static AnyClass,
    manager: &'static AnyClass,
}

impl Kit {
    fn load() -> Result<Self> {
        let bundle = NSBundle::bundleWithPath(ns_string!(
            "/System/Library/Frameworks/ScreenCaptureKit.framework"
        ))
        .ok_or(UNAVAILABLE)?;
        // SAFETY: load only Apple's system framework, never a caller-supplied bundle.
        // Objective-C classes stay loaded for the lifetime of the process.
        unsafe { bundle.loadAndReturnError() }.map_err(|_| UNAVAILABLE)?;
        let kit = Self {
            content: bundle
                .classNamed(ns_string!("SCShareableContent"))
                .ok_or(UNAVAILABLE)?,
            filter: bundle
                .classNamed(ns_string!("SCContentFilter"))
                .ok_or(UNAVAILABLE)?,
            config: bundle
                .classNamed(ns_string!("SCStreamConfiguration"))
                .ok_or(UNAVAILABLE)?,
            manager: bundle
                .classNamed(ns_string!("SCScreenshotManager"))
                .ok_or(UNAVAILABLE)?,
        };
        kit.manager
            .class_method(sel!(captureImageWithFilter:configuration:completionHandler:))
            .ok_or(UNAVAILABLE)?;
        Ok(kit)
    }

    fn start(
        self,
        content: &AnyObject,
        geometry: Geometry,
        deadline: Instant,
        tx: Sender<Still>,
    ) -> Result<()> {
        // SAFETY: SCShareableContent.displays is an NSArray<SCDisplay *>.
        let displays: Retained<NSArray> = unsafe { msg_send![content, displays] };
        let mut found = None;
        for index in 0..displays.count() {
            let display = displays.objectAtIndex(index);
            // SAFETY: SCDisplay.displayID is a CGDirectDisplayID (uint32_t).
            let id: u32 = unsafe { msg_send![&*display, displayID] };
            if id == geometry.id && found.replace(display).is_some() {
                return Err("ambiguous ScreenCaptureKit display".into());
            }
        }
        let display = found.ok_or(LOST)?;
        let excluded = NSArray::<AnyObject>::new();
        // SAFETY: the filter initializer takes SCDisplay and NSArray<SCWindow *>.
        // The empty exclusion list selects the entire display including the desktop.
        let filter: Retained<AnyObject> = unsafe {
            let alloc: Allocated<AnyObject> = msg_send![self.filter, alloc];
            msg_send![alloc, initWithDisplay: &*display, excludingWindows: &*excluded]
        };
        // SAFETY: SCContentFilter's macOS 14 geometry is CGRect in points and float.
        let rect: NSRect = unsafe { msg_send![&*filter, contentRect] };
        let scale: f32 = unsafe { msg_send![&*filter, pointPixelScale] };
        if rect.size != geometry.bounds.size
            || pixel_size(rect.size, f64::from(scale))? != geometry.size
        {
            return Err(LOST.into());
        }

        // SAFETY: SCStreamConfiguration on 14+ takes size_t dimensions, OSType,
        // BOOL and NSInteger (SCCaptureResolutionBest = 1). SDR is the default
        // on 15+ and the only format on 14. Preserve the display color profile.
        let config: Retained<AnyObject> = unsafe { msg_send![self.config, new] };
        unsafe {
            let _: () = msg_send![&*config, setWidth: geometry.size[0] as usize];
            let _: () = msg_send![&*config, setHeight: geometry.size[1] as usize];
            let _: () = msg_send![&*config, setPixelFormat: u32::from_be_bytes(*b"BGRA")];
            let _: () = msg_send![&*config, setShowsCursor: false];
            let _: () = msg_send![&*config, setCaptureResolution: 1_isize];
        }
        let completion = RcBlock::new(move |image: *mut CGImage, error: *mut NSError| {
            let result = callback_result(image, error).map(|image| {
                // SAFETY: SCScreenshotManager lends a CGImageRef only during
                // this callback. Retain it before sending it to the main thread.
                unsafe { CFRetained::retain(image) }
            });
            let _ = tx.send(result);
        });
        ready(geometry, deadline)?;
        // SAFETY: the checked class method accepts the above filter/config and
        // copies its (CGImageRef, NSError *) block for asynchronous delivery.
        unsafe {
            let _: () = msg_send![self.manager,
                captureImageWithFilter: &*filter,
                configuration: &*config,
                completionHandler: &*completion
            ];
        }
        Ok(())
    }
}

fn callback_result<T>(value: *mut T, error: *mut NSError) -> Result<NonNull<T>> {
    // SAFETY: both completion handlers receive a nullable NSError valid for the call.
    if let Some(error) = unsafe { error.as_ref() } {
        return Err(match error.code() {
            -3801 => DENIED.into(),
            -3815 => LOST.into(),
            -3817 => "screen capture stopped by user".into(),
            code => format!("ScreenCaptureKit failed (code {code})"),
        });
    }
    NonNull::new(value).ok_or_else(|| "ScreenCaptureKit returned no content".into())
}

fn ready(geometry: Geometry, deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(TIMEOUT.into());
    }
    if !geometry.current() {
        return Err(LOST.into());
    }
    if !CGPreflightScreenCaptureAccess() {
        return Err(DENIED.into());
    }
    Ok(())
}

pub(super) fn capture(geometry: Geometry, deadline: Instant) -> Still {
    let kit = Kit::load()?;
    let (tx, rx) = mpsc::channel();
    let completion = RcBlock::new(move |content: *mut AnyObject, error: *mut NSError| {
        let result = callback_result(content, error).and_then(|content| {
            // SAFETY: SCShareableContent is borrowed only within its completion.
            let content = unsafe { content.as_ref() };
            kit.start(content, geometry, deadline, tx.clone())
        });
        if let Err(reason) = result {
            let _ = tx.send(Err(reason));
        }
    });
    ready(geometry, deadline)?;
    // SAFETY: the copied block has SCShareableContent's (content, error) ABI;
    // neither callback references the stack or any AppKit object.
    unsafe {
        let _: () = msg_send![kit.content, getShareableContentWithCompletionHandler: &*completion];
    }
    drop(completion);
    // Keep the main queue available for framework completions and display changes.
    let run_loop = NSRunLoop::currentRunLoop();
    loop {
        if Instant::now() >= deadline {
            return Err(TIMEOUT.into());
        }
        if !geometry.current() {
            return Err(LOST.into());
        }
        match rx.try_recv() {
            Ok(result) => return result,
            Err(TryRecvError::Disconnected) => return Err("capture interrupted".into()),
            Err(TryRecvError::Empty) => autoreleasepool(|_| {
                let until = NSDate::dateWithTimeIntervalSinceNow(0.01);
                // SAFETY: Foundation's default mode is a process-lifetime constant.
                run_loop.runMode_beforeDate(unsafe { NSDefaultRunLoopMode }, &until);
            }),
        }
    }
}
