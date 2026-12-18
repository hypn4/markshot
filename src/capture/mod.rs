//! One oriented, cursor-free display frame in, one selected PNG out.

use std::path::Path;

use markshot::image_io::SourceImage;
use serde::{Deserialize, Serialize};

mod frame;
mod hud;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod selector;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod store;
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
mod target;
#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use self::linux as native;
#[cfg(target_os = "macos")]
use self::macos as native;
#[cfg(target_os = "windows")]
use self::windows as native;

/// Top-left x, y, width and height in delivered pixels, right and bottom excluded.
type Region = [u32; 4];
type Result<T, E = String> = std::result::Result<T, E>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Drag,
    Region(Region),
    Repeat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Request {
    pub(super) mode: Mode,
    pub(super) display: Option<u32>,
    pub(super) allow_prompt: bool,
}

/// Clockwise rotation already applied to the delivered pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Rotation {
    R0,
    R90,
    R180,
    R270,
}

#[derive(Clone, Debug, PartialEq)]
struct Meta {
    size: [u32; 2],
    rotation: Rotation,
    stable_id: Option<String>,
    number: Option<u32>,
    scale: Option<f64>,
}

#[cfg(any(test, target_os = "macos", target_os = "windows"))]
#[derive(Clone, Debug, PartialEq)]
struct Display {
    meta: Meta,
    primary: bool,
    pointer: bool,
    origin: [i32; 2],
}

#[derive(Debug)]
struct Shot {
    meta: Meta,
    region: Region,
    image: SourceImage,
}

/// Unlike a display number or a session handle, this identity must survive re-enumeration.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    stable_id: String,
    size: [u32; 2],
    rotation: Rotation,
    scale: f64,
    region: Region,
}

impl Record {
    fn from_shot(shot: &Shot) -> Option<Self> {
        let record = Self {
            stable_id: shot.meta.stable_id.clone()?,
            size: shot.meta.size,
            rotation: shot.meta.rotation,
            scale: shot.meta.scale?,
            region: shot.region,
        };
        record.validate().ok()?;
        Some(record)
    }

    fn validate(&self) -> Result<()> {
        if self.stable_id.trim().is_empty() || !self.scale.is_finite() || self.scale <= 0.0 {
            return Err("invalid saved display identity or scale".to_owned());
        }
        frame::validate(self.region, self.size)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
pub(super) fn run(req: &Request, out: &Path) -> Result<()> {
    let state = store::state_path()?;
    let store = store::Store::prepare(out, &state)?;
    let saved = (req.mode == Mode::Repeat)
        .then(|| store.load())
        .transpose()?;
    let shot = native::acquire(req, saved.as_ref())?;
    store.publish(shot, &mut std::io::stdout().lock())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub(super) fn run(_: &Request, _: &Path) -> Result<()> {
    Err("screen capture is unsupported on this platform".to_owned())
}
