//! Borrow one dequeued buffer only until `pw_stream_queue_buffer`.
//! Layouts: <https://github.com/PipeWire/pipewire/tree/1.4.9/spa/include/spa/buffer>
//! (`buffer.h`, `meta.h`) and the stable `pw_buffer` prefix in
//! <https://github.com/PipeWire/pipewire/blob/1.4.9/src/pipewire/stream.h>

use std::slice;

use markshot::image_io::{ColorSpace, SourceImage};

use super::spa::{self, BGRA, BGRX, Format, RGBA};
use super::{Proof, Region, Result, Rotation, frame};

pub(super) struct Frozen {
    pub transform: u32,
    pub size: [u32; 2],
    pub rotation: Rotation,
    pub image: SourceImage,
}

#[repr(C)]
pub(super) struct PwBuffer {
    buffer: *const Buffer,
}

#[repr(C)]
struct Buffer {
    n_metas: u32,
    n_datas: u32,
    metas: *const Metadata,
    datas: *const Data,
}

#[repr(C)]
struct Metadata {
    kind: u32,
    size: u32,
    data: *const u32,
}

#[repr(C)]
struct Data {
    kind: u32,
    flags: u32,
    fd: i64,
    mapoffset: u32,
    maxsize: u32,
    base: *const u8,
    chunk: *const Chunk,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct Chunk {
    offset: u32,
    size: u32,
    stride: i32,
    flags: i32,
}

const INVALID: &str = "invalid or truncated PipeWire buffer";
const CORRUPT: &str = "corrupt or incomplete PipeWire video frame";

#[derive(Clone, Copy)]
pub(super) enum Read<'a> {
    Freeze(Option<Region>),
    Probe(&'a Proof, u32),
}

pub(super) enum Reading {
    Skip,
    Frozen(Frozen),
    Confirmed,
}

/// SAFETY: `buffer` is owned by the active stream and currently dequeued.
/// `PipeWire` owns all arrays and mappings for the duration of this call.
pub(super) unsafe fn read(
    buffer: *const PwBuffer,
    format: Format,
    action: Read<'_>,
) -> Result<Reading> {
    // SAFETY: only follow non-null pointers from the dequeued buffer. The
    // buffer ABI guarantees storage for n_metas, n_datas and their chunks.
    let (buffer, data, chunk) = unsafe {
        let buffer = (*buffer).buffer.as_ref().ok_or(INVALID)?;
        if buffer.n_datas != 1 || buffer.n_metas > 32 {
            return Err(INVALID.into());
        }
        let data = buffer.datas.as_ref().ok_or(INVALID)?;
        (buffer, data, *data.chunk.as_ref().ok_or(INVALID)?)
    };
    if chunk.flags & 1 != 0 {
        return Err(CORRUPT.into());
    }
    if chunk.size == 0 || chunk.flags & 2 != 0 {
        return Ok(Reading::Skip); // A metadata-only update is not a frame.
    }
    if !matches!(data.kind, 1 | 2) || data.base.is_null() || data.flags & 1 == 0 {
        return Err("PipeWire did not deliver readable CPU memory".into());
    }
    let rows = layout(format, chunk, data.maxsize)?;
    let metas: &[Metadata] = if buffer.n_metas == 0 {
        &[]
    } else {
        if buffer.metas.is_null() {
            return Err(INVALID.into());
        }
        // SAFETY: count checked above, storage borrowed from the live buffer.
        unsafe { slice::from_raw_parts(buffer.metas, buffer.n_metas as usize) }
    };
    let mut seen = 0;
    let mut transform = 0;
    for meta in metas {
        let required = match meta.kind {
            spa::HEADER => 32,
            spa::CROP => 16,
            spa::TRANSFORM => 4,
            _ => continue,
        };
        if meta.data.is_null() || meta.size < required || seen & (1 << meta.kind) != 0 {
            return Err(INVALID.into());
        }
        seen |= 1 << meta.kind;
        // SAFETY: the declared metadata covers the required prefix, even
        // for a non-aligned producer. Only the flags are read from Header.
        let first = unsafe { meta.data.read_unaligned() };
        match meta.kind {
            spa::HEADER if first & 0b11_1010 != 0 => return Err(CORRUPT.into()),
            spa::TRANSFORM => transform = first,
            spa::CROP => {
                // SAFETY: spa_meta_region has four consecutive 32-bit fields.
                let [x, y, w, h] = unsafe { meta.data.cast::<[u32; 4]>().read_unaligned() };
                if [x, y, w, h] != [0; 4] && [x, y, w, h] != [0, 0, format.size[0], format.size[1]]
                {
                    return Err("unsupported PipeWire video crop".into());
                }
            }
            _ => {}
        }
    }
    // SAFETY: MAP_BUFFERS supplies the mapped base (mapoffset already
    // accounted for); layout checked all source rows against this mapping.
    unsafe {
        match action {
            Read::Freeze(region) => rows.copy(data.base, transform, region).map(Reading::Frozen),
            Read::Probe(proof, frozen_transform) => {
                if transform != frozen_transform {
                    return Err("PipeWire video orientation changed".into());
                }
                if rows.probe(data.base, transform, proof)? {
                    Ok(Reading::Confirmed)
                } else {
                    Ok(Reading::Skip)
                }
            }
        }
    }
}

struct Rows {
    format: Format,
    offset: usize,
    stride: usize,
}

fn layout(format: Format, chunk: Chunk, maxsize: u32) -> Result<Rows> {
    frame::rgba_len(format.size)?;
    let [w, h] = format.size;
    let row = u64::from(w) * 4;
    let stride = u32::try_from(chunk.stride).map_err(|_| INVALID)?;
    let needed = u64::from(h - 1) * u64::from(stride) + row;
    if chunk.flags != 0
        || u64::from(stride) < row
        || needed > u64::from(chunk.size)
        || chunk
            .offset
            .checked_add(chunk.size)
            .is_none_or(|end| end > maxsize)
        || isize::try_from(maxsize).is_err()
    {
        return Err(INVALID.into());
    }
    Ok(Rows {
        format,
        offset: chunk.offset as usize,
        stride: stride as usize,
    })
}

impl Rows {
    fn orientation(&self, transform: u32) -> Result<(Rotation, [u32; 2])> {
        let rotation = match transform {
            0 | 4 => Rotation::R0,
            1 | 5 => Rotation::R90,
            2 | 6 => Rotation::R180,
            3 | 7 => Rotation::R270,
            _ => return Err("unknown PipeWire video transform".into()),
        };
        let [w, h] = self.format.size;
        let size = if transform & 1 == 0 { [w, h] } else { [h, w] };
        Ok((rotation, size))
    }

    /// SAFETY: `base` covers this validated layout and `(x, y)` lies within
    /// the oriented frame. SPA describes the applied horizontal flip then
    /// counter-clockwise rotation. Sample in viewing order to undo both.
    unsafe fn rgb(&self, base: *const u8, transform: u32, x: u32, y: u32) -> Result<[u8; 3]> {
        let [w, h] = self.format.size;
        let x = if transform & 4 == 0 {
            x
        } else if transform & 1 == 0 {
            w - 1 - x
        } else {
            h - 1 - x
        };
        let (sx, sy) = match transform & 3 {
            0 => (x, y),
            1 => (y, h - 1 - x),
            2 => (w - 1 - x, h - 1 - y),
            _ => (w - 1 - y, x),
        };
        let offset = self.offset + sy as usize * self.stride + sx as usize * 4;
        // SAFETY: inverse mapping stays within the source rows. Do not
        // touch row padding or the uninitialized RGBx filler.
        let [first, green, last] = unsafe {
            let pixel = base.add(offset);
            if matches!(self.format.pixel, RGBA | BGRA) && *pixel.add(3) != 255 {
                return Err("nonopaque PipeWire monitor frame".into());
            }
            pixel.cast::<[u8; 3]>().read()
        };
        Ok(if matches!(self.format.pixel, BGRX | BGRA) {
            [last, green, first]
        } else {
            [first, green, last]
        })
    }

    /// SAFETY: `base` must cover this validated `Rows` layout until return.
    unsafe fn probe(&self, base: *const u8, transform: u32, proof: &Proof) -> Result<bool> {
        let (_, size) = self.orientation(transform)?;
        proof.matches(size, |x, y| {
            // SAFETY: matches generates only interior points in `size`.
            unsafe { self.rgb(base, transform, x, y) }
        })
    }

    /// SAFETY: `base` must cover this validated `Rows` layout until return.
    unsafe fn copy(
        &self,
        base: *const u8,
        transform: u32,
        region: Option<Region>,
    ) -> Result<Frozen> {
        let (rotation, size) = self.orientation(transform)?;
        let extent = region.unwrap_or([0, 0, size[0], size[1]]);
        frame::validate(extent, size)?;
        let [left, top, width, height] = extent;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(frame::rgba_len([width, height])?)
            .map_err(|_| "not enough memory for video frame")?;
        for y in top..top + height {
            for x in left..left + width {
                // SAFETY: validate checked the oriented region above.
                let [r, g, b] = unsafe { self.rgb(base, transform, x, y)? };
                rgba.extend_from_slice(&[r, g, b, 255]);
            }
        }
        Ok(Frozen {
            transform,
            size,
            rotation,
            image: SourceImage {
                width,
                height,
                rgba,
                dpi: None,
                icc: None,
                color_space: ColorSpace::Srgb,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::spa::RGBX;
    use super::*;

    #[test]
    fn malformed_metadata_and_dma_are_not_pixels() {
        let format = Format {
            size: [1, 1],
            pixel: RGBX,
        };
        let chunk = Chunk {
            offset: 0,
            size: 4,
            stride: 4,
            flags: 0,
        };
        let bytes: [u8; 4] = [3, 2, 1, 0];
        let data = Data {
            kind: 3,
            flags: 1,
            fd: -1,
            mapoffset: 0,
            maxsize: 4,
            base: bytes.as_ptr(),
            chunk: &raw const chunk,
        };
        let transform = 0u32;
        let meta = Metadata {
            kind: spa::TRANSFORM,
            size: 3,
            data: &raw const transform,
        };
        let buffer = Buffer {
            n_metas: 0,
            n_datas: 1,
            metas: &raw const meta,
            datas: &raw const data,
        };
        let pw = PwBuffer {
            buffer: &raw const buffer,
        };
        // SAFETY: all ABI fixtures and backing pixels live through both calls.
        unsafe {
            assert!(read(&raw const pw, format, Read::Freeze(None)).is_err());
            let cpu = Data { kind: 2, ..data };
            let bad_meta = Buffer {
                n_metas: 1,
                datas: &raw const cpu,
                ..buffer
            };
            let pw = PwBuffer {
                buffer: &raw const bad_meta,
            };
            assert!(read(&raw const pw, format, Read::Freeze(None)).is_err());
        }
    }

    #[test]
    fn truncated_chunks() -> Result<()> {
        let format = Format {
            size: [2, 2],
            pixel: BGRX,
        };
        let chunk = Chunk {
            offset: 4,
            size: 20,
            stride: 12,
            flags: 0,
        };
        assert!(layout(format, chunk, 23).is_err());
        assert!(layout(format, Chunk { size: 19, ..chunk }, 24).is_err());
        assert!(
            layout(
                format,
                Chunk {
                    offset: u32::MAX,
                    ..chunk
                },
                24
            )
            .is_err()
        );
        assert!(layout(format, Chunk { stride: 4, ..chunk }, 24).is_err());
        assert!(layout(format, Chunk { flags: 1, ..chunk }, 24).is_err());
        assert!(
            layout(
                format,
                Chunk {
                    stride: -12,
                    ..chunk
                },
                24
            )
            .is_err()
        );
        let data: [u8; 24] = [
            0, 0, 0, 0, 3, 2, 1, 0, 6, 5, 4, 0, 100, 101, 102, 103, 9, 8, 7, 0, 12, 11, 10, 0,
        ];
        let rows = layout(format, chunk, 24)?;
        // SAFETY: fixed-size fixture covers the complete validated layout.
        let frame = unsafe { rows.copy(data.as_ptr(), 1, Some([1, 1, 1, 1]))? };
        assert_eq!(frame.image.rgba, [4, 5, 6, 255]);
        Ok(())
    }

    #[test]
    fn proof_samples_the_same_oriented_padded_grid() -> Result<()> {
        let proof = Proof::with_nonce([0b1001_1011; 16]);
        let mut pattern = vec![0; 64 * 32 * 4];
        proof.paint(&mut tiny_skia::PixmapMut::from_bytes(&mut pattern, 64, 32).unwrap())?;
        let format = Format {
            size: [32, 64],
            pixel: BGRX,
        };
        let chunk = Chunk {
            offset: 4,
            size: 136 * 64,
            stride: 136,
            flags: 0,
        };
        let mut raw = vec![0; 4 + 136 * 64];
        // The producer stored a 90° counter-clockwise image with padding.
        for y in 0..32 {
            for x in 0..64 {
                let dst = 4 + (63 - x) * 136 + y * 4;
                let src = (y * 64 + x) * 4;
                raw[dst..dst + 4].copy_from_slice(&pattern[src..src + 4]);
            }
        }
        let rows = layout(format, chunk, 4 + 136 * 64)?;
        // SAFETY: exact fixture bounds validated above.
        unsafe {
            assert!(rows.probe(raw.as_ptr(), 1, &proof)?);
            assert!(!rows.probe(raw.as_ptr(), 3, &proof)?);
            assert!(rows.probe(raw.as_ptr(), 8, &proof).is_err());
        }
        Ok(())
    }

    #[test]
    fn quarter_turn_changes_the_grid_before_validation() -> Result<()> {
        let format = Format {
            size: [2, 1],
            pixel: RGBX,
        };
        let data: [u8; 8] = [5, 6, 7, 0, 8, 9, 10, 0];
        let chunk = Chunk {
            offset: 0,
            size: 8,
            stride: 8,
            flags: 0,
        };
        let rows = layout(format, chunk, 8)?;
        // SAFETY: fixed-size fixture covers both source pixels.
        unsafe {
            let frame = rows.copy(data.as_ptr(), 1, None)?;
            assert_eq!(frame.size, [1, 2]);
            assert_eq!(frame.image.rgba, [5, 6, 7, 255, 8, 9, 10, 255]);
            assert!(rows.copy(data.as_ptr(), 1, Some([1, 0, 1, 1])).is_err());
            assert!(rows.copy(data.as_ptr(), 8, None).is_err());
        }
        Ok(())
    }
}
