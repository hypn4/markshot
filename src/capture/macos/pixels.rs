use markshot::image_io::{ColorSpace, SourceImage};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBlendMode, CGColorSpace, CGColorSpaceModel, CGContext, CGImage,
    CGImageAlphaInfo, CGImageByteOrderInfo, CGInterpolationQuality, kCGColorSpaceDisplayP3,
    kCGColorSpaceSRGB,
};
use objc2_foundation::{NSPoint, NSRect, NSSize};

use super::super::{Region, Result, frame};

const FORMAT: u32 = CGImageByteOrderInfo::Order32Big.0 | CGImageAlphaInfo::PremultipliedLast.0;

pub(super) fn extract(image: &CGImage, size: [u32; 2], extent: Region) -> Result<SourceImage> {
    frame::validate(extent, size)?;
    let [x, y, width, height] = extent;
    let src = Some(image);
    if CGImage::width(src) != size[0] as usize || CGImage::height(src) != size[1] as usize {
        return Err("unexpected ScreenCaptureKit frame dimensions".into());
    }
    let space = CGImage::color_space(src).ok_or("missing screenshot color space")?;
    if CGImage::bits_per_component(src) != 8
        || CGImage::bits_per_pixel(src) != 32
        || CGColorSpace::model(Some(&space)) != CGColorSpaceModel::RGB
        || space.is_hdr()
        || space.uses_extended_range()
    {
        return Err("expected an SDR RGB screenshot".into());
    }
    let profile = CGColorSpace::icc_data(Some(&space)).ok_or("missing screenshot ICC profile")?;
    let color_space = match CGColorSpace::name(Some(&space)).as_deref() {
        // SAFETY: immutable CoreGraphics color-space name constants.
        Some(name) if name == unsafe { kCGColorSpaceSRGB } => ColorSpace::Srgb,
        Some(name) if name == unsafe { kCGColorSpaceDisplayP3 } => ColorSpace::DisplayP3,
        _ => ColorSpace::Other,
    };

    // Draw once into the final allocation, in the source's own color space.
    // Bitmap contexts have a bottom-left user origin but top-down image rows.
    // Translate the whole image by integer pixels; no resize or provider copy.
    let mut rgba = vec![0; frame::rgba_len([width, height])?];
    let rect = NSRect::new(
        NSPoint::new(-f64::from(x), -f64::from(size[1] - y - height)),
        NSSize::new(f64::from(size[0]), f64::from(size[1])),
    );
    // SAFETY: four bytes per pixel, length checked by rgba_len. The context
    // exclusively borrows the backing allocation until explicitly dropped.
    let context = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast(),
            width as usize,
            height as usize,
            8,
            width as usize * 4,
            Some(&space),
            FORMAT,
        )
    }
    .ok_or("unsupported screenshot color profile")?;
    CGContext::set_blend_mode(Some(&context), CGBlendMode::Copy);
    CGContext::set_interpolation_quality(Some(&context), CGInterpolationQuality::None);
    CGContext::draw_image(Some(&context), rect, src);
    drop(context);

    for [r, g, b, alpha] in rgba.as_chunks_mut::<4>().0 {
        if *alpha != 0 && *alpha != 255 {
            let a = u16::from(*alpha);
            for sample in [r, g, b] {
                *sample = u8::try_from((u16::from(*sample) * 255 + a / 2) / a)
                    .map_err(|_| "invalid premultiplied screenshot pixel")?;
            }
        }
    }
    Ok(SourceImage {
        width,
        height,
        rgba,
        dpi: None,
        icc: Some(profile.to_vec()),
        color_space,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_graphics::CGBitmapContextCreateImage;

    #[test]
    fn crop_uses_top_down_coordinates_and_the_source_profile() -> Result<()> {
        let space =
            CGColorSpace::with_name(Some(unsafe { kCGColorSpaceSRGB })).ok_or("missing sRGB")?;
        let mut data = [
            9_u8, 8, 7, 255, 11, 12, 13, 255, 19, 18, 17, 255, 21, 22, 23, 255,
        ];
        // SAFETY: the two rows are valid and remain alive through the image read.
        let context = unsafe {
            CGBitmapContextCreate(data.as_mut_ptr().cast(), 2, 2, 8, 8, Some(&space), FORMAT)
        }
        .ok_or("no test context")?;
        let image = CGBitmapContextCreateImage(Some(&context)).ok_or("no test image")?;
        let corner = extract(&image, [2, 2], [1, 0, 1, 1])?;
        assert_eq!(corner.rgba, [11, 12, 13, 255]);
        assert_eq!(
            corner.icc,
            CGColorSpace::icc_data(Some(&space)).map(|p| p.to_vec())
        );
        assert!(extract(&image, [1, 2], [0, 0, 1, 1]).is_err());
        Ok(())
    }
}
