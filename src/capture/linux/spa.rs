//! Native-endian SPA PODs; no builder/parser symbols are required at runtime.
//! ABI: <https://github.com/PipeWire/pipewire/tree/1.4.9/spa/include/spa>
//! `utils/type.h`, `pod/{pod,iter}.h`, `param/{param,format,buffers}.h`,
//! `param/video/{raw,color}.h`. POD byte counts exclude their 8-byte header;
//! properties are padded to 8 bytes, including the last one.

use std::slice;

use super::{Result, frame};

const ID: u32 = 3;
const INT: u32 = 4;
const RECTANGLE: u32 = 10;
const OBJECT: u32 = 15;
const CHOICE: u32 = 19;
const MANDATORY: u32 = 1 << 3;

const FORMAT_OBJECT: u32 = 0x40003;
const ENUM_FORMAT: u32 = 3;
pub(super) const FORMAT: u32 = 4;
const MEDIA_TYPE: u32 = 1;
const MEDIA_SUBTYPE: u32 = 2;
const VIDEO: u32 = 2;
const RAW: u32 = 1;
const PIXEL: u32 = 0x20001;
const MODIFIER: u32 = 0x20002;
const SIZE: u32 = 0x20003;
const INTERLACE: u32 = 0x20007;
const RANGE: u32 = 0x2000c;
const MATRIX: u32 = 0x2000d;
const TRANSFER: u32 = 0x2000e;
const PRIMARIES: u32 = 0x2000f;
const SRGB: u32 = 7;
const FULL: u32 = 1;
const RGB: u32 = 1;
const BT709: u32 = 1;

pub(super) const RGBX: u32 = 7;
pub(super) const BGRX: u32 = 8;
pub(super) const RGBA: u32 = 11;
pub(super) const BGRA: u32 = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Format {
    pub size: [u32; 2],
    pub pixel: u32,
}

#[repr(C, align(8))]
pub(super) struct Pod<const N: usize>([u32; N]);

impl<const N: usize> Pod<N> {
    #[allow(clippy::cast_possible_truncation)] // Fixed PODs, at most 54 words.
    const fn object(mut words: [u32; N]) -> Self {
        words[0] = (N as u32 - 2) * 4;
        Self(words)
    }

    pub fn ptr(&self) -> *const u32 {
        self.0.as_ptr()
    }
}

// The single format choice lists the default first, then all alternatives.
// `spa/pod/filter.h` copies unmatched optional properties from the consumer.
// Require producer evidence of all four color properties, not just a matching
// negotiated POD. No modifiers or implicit transfer function.
#[rustfmt::skip]
pub(super) static OFFER: Pod<54> = Pod::object([
    0, OBJECT, FORMAT_OBJECT, ENUM_FORMAT,
    MEDIA_TYPE, 0, 4, ID, VIDEO, 0,
    MEDIA_SUBTYPE, 0, 4, ID, RAW, 0,
    PIXEL, 0, 36, CHOICE, 3, 0, 4, ID, BGRX, BGRX, RGBX, BGRA, RGBA, 0,
    RANGE, MANDATORY, 4, ID, FULL, 0,
    MATRIX, MANDATORY, 4, ID, RGB, 0,
    TRANSFER, MANDATORY, 4, ID, SRGB, 0,
    PRIMARIES, MANDATORY, 4, ID, BT709, 0,
]);

// ParamBuffers: one packed block, MemPtr or MemFd (Choice.Flags), 2..8 slots.
#[rustfmt::skip]
pub(super) static BUFFERS: Pod<32> = Pod::object([
    0, OBJECT, 0x40004, 5,
    1, 0, 28, CHOICE, 1, 0, 4, INT, 3, 2, 8, 0,
    2, 0, 4, INT, 1, 0,
    6, 0, 20, CHOICE, 4, 0, 4, INT, (1 << 1) | (1 << 2), 0,
]);

#[rustfmt::skip]
const fn metadata(kind: u32, bytes: u32) -> Pod<16> {
    Pod::object([
        0, OBJECT, 0x40005, 6,
        1, 0, 4, ID, kind, 0,
        2, 0, 4, INT, bytes, 0,
    ])
}

pub(super) const HEADER: u32 = 1;
pub(super) const CROP: u32 = 2;
pub(super) const TRANSFORM: u32 = 8;
pub(super) static METADATA: [Pod<16>; 3] = [
    metadata(HEADER, 32),
    metadata(CROP, 16),
    metadata(TRANSFORM, 4),
];

const INVALID: &str = "invalid PipeWire video format";
const UNSUPPORTED: &str = "PipeWire did not negotiate packed full-range sRGB video";

/// SAFETY: `pod` must be a complete SPA POD supplied by `param_changed`, valid
/// for this call only. Cap the object size before viewing the borrowed body.
pub(super) unsafe fn format(pod: *const u32) -> Result<Format> {
    if pod.is_null() || !pod.is_aligned() {
        return Err(INVALID.into());
    }
    // SAFETY: the callback guarantees a POD header and its declared payload.
    unsafe {
        let bytes = *pod as usize;
        if *pod.add(1) != OBJECT || !(8..=65536).contains(&bytes) || !bytes.is_multiple_of(8) {
            return Err(INVALID.into());
        }
        parse(slice::from_raw_parts(pod.add(2), bytes / 4))
    }
}

fn parse(body: &[u32]) -> Result<Format> {
    let [FORMAT_OBJECT, FORMAT | ENUM_FORMAT, properties @ ..] = body else {
        return Err(INVALID.into());
    };
    let mut rest = properties;
    let mut pixel = 0;
    let mut size = [0; 2];
    let mut seen = 0u32;
    while !rest.is_empty() {
        let [key, _, bytes, kind, tail @ ..] = rest else {
            return Err(INVALID.into());
        };
        let bytes = *bytes as usize;
        if bytes > tail.len() * 4 || !bytes.is_multiple_of(4) {
            return Err(INVALID.into());
        }
        let value = &tail[..bytes / 4];
        rest = tail.get(bytes.div_ceil(8) * 2..).ok_or(INVALID)?;
        let flag = match *key {
            MEDIA_TYPE => 1,
            MEDIA_SUBTYPE => 2,
            PIXEL => 4,
            SIZE => 8,
            RANGE => 16,
            MATRIX => 32,
            TRANSFER => 64,
            PRIMARIES => 128,
            MODIFIER => return Err(UNSUPPORTED.into()),
            INTERLACE => 256,
            _ => continue,
        };
        if seen & flag != 0 {
            return Err(INVALID.into());
        }
        seen |= flag;
        // spa_pod_object_fixate keeps alternatives but sets Choice.None.
        let (kind, value) = match (*kind, value) {
            (CHOICE, [0, _, len, child, values @ ..]) if matches!(*len, 4 | 8) => {
                (*child, values.get(..*len as usize / 4).ok_or(INVALID)?)
            }
            other => other,
        };
        match (*key, kind, value) {
            (MEDIA_TYPE, ID, [VIDEO])
            | (MEDIA_SUBTYPE, ID, [RAW])
            | (RANGE, ID, [FULL])
            | (MATRIX, ID, [RGB])
            | (TRANSFER, ID, [SRGB])
            | (PRIMARIES, ID, [BT709])
            | (INTERLACE, ID, [0]) => {}
            (PIXEL, ID, [p @ (BGRX | RGBX | BGRA | RGBA)]) => pixel = *p,
            (SIZE, RECTANGLE, [w, h]) => size = [*w, *h],
            _ => return Err(UNSUPPORTED.into()),
        }
    }
    if seen & 255 != 255 {
        return Err(UNSUPPORTED.into());
    }
    frame::rgba_len(size)?;
    Ok(Format { size, pixel })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_fixed_sdr_frames_are_eligible() -> Result<()> {
        // Format object body with a fixated Choice(Id) and a 3x2 rectangle.
        let mut body = [
            0x40003, 4, 1, 0, 4, 3, 2, 0, 2, 0, 4, 3, 1, 0, 0x20001, 0, 20, 19, 0, 0, 4, 3, 8, 0,
            0x20003, 0, 8, 10, 3, 2, 0x2000c, 0, 4, 3, 1, 0, 0x2000d, 0, 4, 3, 1, 0, 0x2000e, 0, 4,
            3, 7, 0, 0x2000f, 0, 4, 3, 1, 0,
        ];
        let format = parse(&body)?;
        assert_eq!(format.size, [3, 2]);
        assert_eq!(format.pixel, BGRX);
        // A producer with only media type, pixel layout and dimensions
        // provides no evidence of SDR. It must neither match the mandatory
        // offer nor be accepted if a backend supplies it directly.
        assert!(parse(&body[..30]).is_err());
        let required = OFFER.0[30..]
            .as_chunks::<6>()
            .0
            .iter()
            .filter(|property| property[1] & (1 << 3) != 0)
            .map(|property| property[0]);
        assert!(required.eq([0x2000c, 0x2000d, 0x2000e, 0x2000f]));
        assert!(parse(&body[..body.len() - 1]).is_err());
        body[46] = 16;
        assert!(parse(&body).is_err());
        body[46] = 7;
        body[18] = 3;
        assert!(parse(&body).is_err());
        body[18] = 0;
        body[28] = u32::MAX;
        assert!(parse(&body).is_err());
        body[16] = u32::MAX;
        assert!(parse(&body).is_err());
        Ok(())
    }
}
