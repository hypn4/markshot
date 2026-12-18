use markshot::image_io::{ColorSpace, MAX_PIXELS, SourceImage, crop_rgba};

use super::{Meta, Region, Result, Shot};

/// Check the full frame before allocating a packed RGBA8 buffer, even for a small crop.
pub(super) fn rgba_len([width, height]: [u32; 2]) -> Result<usize> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > MAX_PIXELS {
        return Err(format!(
            "invalid frame size {width}×{height} (limit {MAX_PIXELS} pixels)"
        ));
    }
    usize::try_from(pixels * 4).map_err(|_| "frame is too large for memory".to_owned())
}

pub(super) fn validate([x, y, w, h]: Region, size: [u32; 2]) -> Result<()> {
    rgba_len(size)?;
    let [width, height] = size;
    if w == 0
        || h == 0
        || x.checked_add(w).is_none_or(|right| right > width)
        || y.checked_add(h).is_none_or(|bottom| bottom > height)
    {
        return Err(format!(
            "region {x},{y},{w},{h} must be nonempty and inside the {width}×{height} frame"
        ));
    }
    Ok(())
}

/// Adapters must first verify SDR delivery (or tone-map to SDR), straight RGBA8
/// and a matching profile. `SourceImage` carries no HDR or transfer metadata.
pub(super) fn finish(
    meta: Meta,
    mut image: SourceImage,
    r: Region,
    extent: Region,
) -> Result<Shot> {
    validate(r, meta.size)?;
    if meta.scale.is_some_and(|s| !s.is_finite() || s <= 0.0) {
        return Err("invalid display scale".to_owned());
    }
    if extent != r && extent != [0, 0, meta.size[0], meta.size[1]] {
        return Err("capture is neither the full frame nor the requested region".to_owned());
    }
    if [image.width, image.height] != [extent[2], extent[3]]
        || image.rgba.len() != rgba_len([image.width, image.height])?
    {
        return Err("pixel buffer does not match the capture extent".to_owned());
    }
    if image.color_space != ColorSpace::Srgb && image.icc.as_ref().is_none_or(Vec::is_empty) {
        return Err("non-sRGB capture requires a matching color profile".to_owned());
    }
    if extent != r {
        image.rgba = crop_rgba(&image.rgba, image.width, r);
        image.width = r[2];
        image.height = r[3];
    }
    Ok(Shot {
        meta,
        region: r,
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{Record, Rotation};

    fn meta() -> Meta {
        Meta {
            size: [2, 2],
            rotation: Rotation::R90,
            stable_id: Some("panel".to_owned()),
            number: Some(2),
            scale: Some(1.25),
        }
    }

    fn image() -> SourceImage {
        SourceImage {
            width: 2,
            height: 2,
            rgba: vec![0, 0, 0, 255, 1, 2, 3, 4, 5, 6, 7, 8, 240, 200, 25, 128],
            dpi: None,
            icc: Some(vec![8, 9, 10]),
            color_space: ColorSpace::DisplayP3,
        }
    }

    #[test]
    fn bounds() {
        assert!(validate([u32::MAX, 0, 2, 1], [4, 3]).is_err());
        assert!(validate([3, 2, 1, 1], [4, 3]).is_ok());
        for region in [
            [0, u32::MAX, 1, 2],
            [3, 2, 1, 2],
            [3, 2, 2, 1],
            [0, 0, 0, 1],
            [0, 0, 1, 0],
        ] {
            assert!(validate(region, [4, 3]).is_err());
        }
        assert!(validate([0, 0, 1, 1], [0, 1]).is_err());
        assert!(validate([0, 0, 1, 1], [16_384, 8193]).is_err());
        assert!(rgba_len([u32::MAX, u32::MAX]).is_err());
    }

    #[test]
    fn full_and_precropped_frames_preserve_the_same_oriented_pixels() -> Result<()> {
        let region = [1, 1, 1, 1];
        let shot = finish(meta(), image(), region, [0, 0, 2, 2])?;
        assert_eq!(shot.image.rgba, [240, 200, 25, 128]);
        assert_eq!(shot.image.icc.as_deref(), Some(&[8, 9, 10][..]));
        assert_eq!(shot.image.color_space, ColorSpace::DisplayP3);
        assert_eq!([shot.image.width, shot.image.height], [1, 1]);
        let pixels = shot.image.rgba.as_ptr();
        let exact = finish(meta(), shot.image, region, region)?;
        assert_eq!(exact.image.rgba.as_ptr(), pixels);
        assert_eq!(exact.meta, meta());
        assert_eq!(exact.region, region);
        Ok(())
    }

    #[test]
    fn rejects_wrong_extent_and_malformed_delivery_before_cropping() {
        let region = [1, 1, 1, 1];
        let full = [0, 0, 2, 2];
        assert!(finish(meta(), image(), region, region).is_err());
        let partial = SourceImage {
            width: 1,
            height: 1,
            rgba: vec![0; 4],
            ..image()
        };
        assert!(finish(meta(), partial, region, [0, 0, 1, 1]).is_err());
        for n in [15, 17] {
            let invalid = SourceImage {
                rgba: vec![0; n],
                ..image()
            };
            assert!(finish(meta(), invalid, region, full).is_err());
        }
    }

    #[test]
    fn repeat_requires_a_stable_identity_and_verifiable_scale() -> Result<()> {
        let full = [0, 0, 2, 2];
        let mut shot = finish(meta(), image(), full, full)?;
        let record = Record::from_shot(&shot).unwrap();
        assert_eq!(record.stable_id, "panel");
        assert_eq!(record.size, [2, 2]);
        assert_eq!(record.region, full);
        assert_eq!(record.rotation, Rotation::R90);
        assert_eq!(Some(record.scale), Some(1.25));
        shot.meta.scale = None;
        assert!(Record::from_shot(&shot).is_none());
        shot.meta.scale = Some(1.25);
        shot.meta.stable_id = None;
        assert!(Record::from_shot(&shot).is_none());
        Ok(())
    }
}
