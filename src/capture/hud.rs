//! Opaque display pixels can be borrowed as premultiplied RGBA. All marks and
//! magnification go to the native overlay's backing store, never to the frame.

use std::io::Write;
use std::sync::OnceLock;

use markshot::geom::{Seg, V2};
use markshot::image_io::SourceImage;
use markshot::text::{Weight, glyph_path, ink_span};
use tiny_skia::{
    BlendMode, Color, FillRule, FilterQuality, Paint, PathBuilder, Pattern, Pixmap, PixmapMut,
    PixmapPaint, PixmapRef, Rect, SpreadMode, Transform,
};

use super::Result;
use super::selector::{Selector, View};

type Bounds = [i32; 4]; // left, top, right, bottom in overlay pixels

pub(super) fn draw(dst: &mut PixmapMut<'_>, src: &SourceImage, selector: &Selector) -> Result<()> {
    let view = selector.view()?;
    if [src.width, src.height] != selector.size {
        return Err("display size changed during selection".into());
    }
    let frame = PixmapRef::from_bytes(&src.rgba, src.width, src.height)
        .filter(|_| src.rgba.len() == src.width as usize * src.height as usize * 4)
        .ok_or("invalid display pixels")?;
    let [width, height] = dimensions(dst);
    let identity = View {
        offset: [0.0; 2],
        units_per_pixel: [1.0; 2],
    };
    if [src.width, src.height] == [dst.width(), dst.height()] && view == identity {
        dst.data_mut()[..src.rgba.len()].copy_from_slice(frame.data());
    } else {
        preview(dst, frame, view, [0, 0, width, height]);
    }

    let scale = pixel(selector.scale.clamp(1.0, 4.0));
    let cursor = view.project(selector.cursor()).map(pixel);
    let region = selector.region();
    if let Some([x, y, w, h]) = region
        && w > 0
        && h > 0
    {
        let [left, top] = view.project([x, y]).map(pixel);
        let [right, bottom] = view.project([x + w, y + h]).map(pixel);
        let bounds = [left, top, right, bottom];
        surround(
            dst,
            bounds,
            [0, 0, width, height],
            Color::from_rgba8(8, 12, 20, 64),
        );
        // At the display perimeter an entirely outside stroke would vanish.
        // Keep it inside there, but never invent a border for an offscreen edge.
        let inset = |start: i32, end: i32, limit: i32| {
            let margin = 2 * scale;
            if end - start <= 2 * margin {
                return (start, end);
            }
            (
                if start < 0 { start } else { start.max(margin) },
                if end > limit {
                    end
                } else {
                    end.min(limit - margin)
                },
            )
        };
        let (left, right) = inset(left, right, width);
        let (top, bottom) = inset(top, bottom, height);
        border(dst, [left, top, right, bottom], scale);
    }
    crosshair(dst, cursor, scale);
    if region.is_some() || selector.lens {
        readout(dst, frame, selector, cursor, scale);
    }
    Ok(())
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "rounded overlay coordinates"
)]
fn pixel(v: f64) -> i32 {
    v.round() as i32
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "tiny-skia uses f32 coordinates"
)]
fn sk(v: impl Into<f64>) -> f32 {
    v.into() as f32
}

fn dimensions(dst: &PixmapMut<'_>) -> [i32; 2] {
    [dst.width(), dst.height()].map(|v| i32::try_from(v).expect("pixmap fits i32"))
}

fn paint_rect(dst: &mut PixmapMut<'_>, bounds: Bounds, paint: &Paint<'_>) {
    let [x, y, r, b] = bounds;
    if x < r && y < b {
        let rect = Rect::from_ltrb(sk(x), sk(y), sk(r), sk(b)).expect("ordered screen bounds");
        dst.fill_rect(rect, paint, Transform::identity(), None);
    }
}

fn fill(dst: &mut PixmapMut<'_>, bounds: Bounds, color: Color) {
    let mut paint = Paint {
        anti_alias: false,
        ..Paint::default()
    };
    paint.set_color(color);
    paint_rect(dst, bounds, &paint);
}

/// Use the same frame-to-overlay map for the image shader and the reticle.
/// Outside the frame (e.g. a corner in the loupe), never extend the edge pixel.
fn preview(dst: &mut PixmapMut<'_>, src: PixmapRef<'_>, view: View, area: Bounds) {
    let [x, y] = view.offset;
    let [sx, sy] = view.units_per_pixel;
    let [right, bottom] = view.project([src.width(), src.height()]).map(pixel);
    let clip = [
        area[0].max(pixel(x)),
        area[1].max(pixel(y)),
        area[2].min(right),
        area[3].min(bottom),
    ];
    if clip != area {
        fill(dst, area, Color::from_rgba8(27, 30, 36, 255));
    }
    let paint = Paint {
        shader: Pattern::new(
            src,
            SpreadMode::Pad,
            FilterQuality::Nearest,
            1.0,
            Transform::from_row(sk(sx), 0.0, 0.0, sk(sy), sk(x), sk(y)),
        ),
        blend_mode: BlendMode::Source,
        anti_alias: false,
        ..Paint::default()
    };
    paint_rect(dst, clip, &paint);
}

/// Non-overlapping strips avoid both a full-size mask and double-darkened corners.
fn surround(dst: &mut PixmapMut<'_>, inner: Bounds, outer: Bounds, color: Color) {
    let [x, y, r, b] = inner;
    let [left, top, right, bottom] = outer;
    fill(dst, [left, top, right, y], color);
    fill(dst, [left, b, right, bottom], color);
    fill(dst, [left, y, x, b], color);
    fill(dst, [r, y, right, b], color);
}

fn border(dst: &mut PixmapMut<'_>, inner: Bounds, scale: i32) {
    let [x, y, r, b] = inner;
    let expand = |n| [x - n, y - n, r + n, b + n];
    surround(dst, inner, expand(scale), Color::WHITE);
    surround(dst, expand(scale), expand(2 * scale), Color::BLACK);
}

fn crosshair(dst: &mut PixmapMut<'_>, [x, y]: [i32; 2], scale: i32) {
    let [w, h] = dimensions(dst);
    // Inset strokes only at actual edges, not at unrelated offscreen positions.
    let start = |at, end| match at {
        0 => 0,
        _ if at == end => end - scale,
        _ => at - scale / 2,
    };
    let left = start(x, w);
    let top = start(y, h);
    let gap = 4 * scale;
    let arm = 14 * scale;
    for bounds in [
        [left, y - arm, left + scale, y - gap],
        [left, y + gap, left + scale, y + arm],
        [x - arm, top, x - gap, top + scale],
        [x + gap, top, x + arm, top + scale],
    ] {
        let [left, top, right, bottom] = bounds;
        fill(
            dst,
            [left - 1, top - 1, right + 1, bottom + 1],
            Color::BLACK,
        );
        fill(dst, bounds, Color::WHITE);
    }
}

/// Prefer the quadrant beyond the active corner; flip before the readout
/// collides with a display edge. The lens and its dimensions move as one.
fn readout(
    dst: &mut PixmapMut<'_>,
    src: PixmapRef<'_>,
    selector: &Selector,
    [x, y]: [i32; 2],
    scale: i32,
) {
    let [cx, cy] = selector.cursor();
    let mut bytes = [0; 21]; // two u32 values and the separator
    let mut digits = &mut bytes[..];
    let mut reverse = [false; 2];
    if let Some([left, top, w, h]) = selector.region() {
        write!(digits, "{w}x{h}").expect("dimensions fit the stack buffer");
        reverse = [cx == left, cy == top];
    }
    let count = 21 - digits.len();
    let label = &bytes[..count];
    let label_width = (9 * i32::try_from(count).unwrap() + 22) * scale;
    let label_height = if label.is_empty() { 0 } else { 26 * scale };
    let side = if selector.lens { 112 * scale } else { 0 };
    let width = label_width.max(side + 4 * scale);
    let height = label_height + side + if selector.lens { 4 * scale } else { 0 };
    let [w, h] = dimensions(dst);
    let place = |pos: i32, len: i32, end: i32, before: bool| {
        let gap = 19 * scale;
        let low = pos - gap - len;
        let high = pos + gap;
        let start = if (before && low >= 0) || high + len > end {
            low
        } else {
            high
        };
        start.clamp(0, (end - len).max(0))
    };
    let left = place(x, width, w, reverse[0]);
    let top = place(y, height, h, reverse[1]);
    fill(
        dst,
        [left, top, left + width, top + height],
        Color::from_rgba8(16, 18, 22, 255),
    );
    if selector.lens {
        let mx = left + width / 2;
        let my = top + 2 * scale + side / 2;
        let half = side / 2;
        let area = [mx - half, my - half, mx + half, my + half];
        let step = f64::from(8 * scale);
        let loupe = View {
            offset: [
                f64::from(mx) - f64::from(cx) * step,
                f64::from(my) - f64::from(cy) * step,
            ],
            units_per_pixel: [step; 2],
        };
        preview(dst, src, loupe, area);
        border(dst, area, scale);
        crosshair(dst, [mx, my], scale);
    }
    if !label.is_empty() {
        let origin = [
            left + (width - label_width) / 2 + 8 * scale,
            top + height - label_height,
        ];
        measure(dst, label, origin, scale);
    }
}

/// Rasterize Inter Medium just once per display density. Centering each digit
/// in the same advance keeps the live dimensions steady as values change.
fn measure(dst: &mut PixmapMut<'_>, text: &[u8], [mut x, y]: [i32; 2], scale: i32) {
    static GLYPHS: [OnceLock<[Pixmap; 11]>; 4] = [const { OnceLock::new() }; 4];
    let cache = &GLYPHS[usize::try_from(scale - 1).unwrap()];
    let glyphs = cache.get_or_init(|| {
        ['0', '1', '2', '3', '4', '5', '6', '7', '8', '9', '×'].map(|ch| glyph(ch, scale))
    });
    for &byte in text {
        let index = if byte == b'x' {
            x += 3 * scale;
            10
        } else {
            usize::from(byte - b'0')
        };
        dst.draw_pixmap(
            x,
            y,
            glyphs[index].as_ref(),
            &PixmapPaint::default(),
            Transform::identity(),
            None,
        );
        x += if byte == b'x' { 12 } else { 9 } * scale;
    }
}

fn glyph(ch: char, scale: i32) -> Pixmap {
    let width = 9 * scale;
    let size = f64::from(14 * scale);
    let (left, right) = ink_span(ch, Weight::Medium, size);
    let origin = V2 {
        x: (f64::from(width) - left - right) / 2.0,
        y: -f64::from(18 * scale),
    };
    let mut path = PathBuilder::new();
    for seg in glyph_path(ch, Weight::Medium, size, origin).0 {
        match seg {
            Seg::Move(p) => path.move_to(sk(p.x), sk(-p.y)),
            Seg::Line(p) => path.line_to(sk(p.x), sk(-p.y)),
            Seg::Cubic(a, b, c) => {
                path.cubic_to(sk(a.x), sk(-a.y), sk(b.x), sk(-b.y), sk(c.x), sk(-c.y));
            }
            Seg::Close => path.close(),
        }
    }
    let mut image = Pixmap::new(width.try_into().unwrap(), (26 * scale).try_into().unwrap())
        .expect("small glyph cell");
    let mut paint = Paint::default();
    paint.set_color(Color::WHITE);
    image.fill_path(
        &path
            .finish()
            .expect("Inter contains digits and multiplication sign"),
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
    image
}

#[cfg(test)]
mod tests {
    use markshot::image_io::{ColorSpace, SourceImage};
    use tiny_skia::Pixmap;

    use super::draw;
    use crate::capture::selector::{Event, Key, Selector};
    use crate::capture::{Meta, Result, Rotation};

    #[test]
    fn full_screen_drag_retains_a_visible_border_and_readout() -> Result<()> {
        let mut selector = Selector::new(&Meta {
            size: [640, 480],
            rotation: Rotation::R0,
            scale: Some(2.0),
            number: None,
            stable_id: None,
        });
        let src = SourceImage {
            width: 640,
            height: 480,
            rgba: [47, 51, 63, 255].repeat(640 * 480),
            dpi: None,
            icc: None,
            color_space: ColorSpace::Srgb,
        };
        selector.input(Event::View {
            offset: [0.0; 2],
            units_per_pixel: [1.0; 2],
        })?;
        selector.input(Event::Pointer([0.0; 2]))?;
        selector.input(Event::Down)?;
        selector.input(Event::Pointer([640.0, 480.0]))?;
        let mut dst = Pixmap::new(640, 480).unwrap();
        draw(&mut dst.as_mut(), &src, &selector)?;
        assert_ne!(dst.pixel(0, 200), dst.pixel(320, 200));
        // Exclude the perimeter and the crosshair itself: the measurement
        // must fit back inside the display when the cursor reaches the corner.
        let (pixels, _) = dst.data().as_chunks::<4>();
        let (rows, _) = pixels.as_chunks::<640>();
        assert!(
            rows[240..470]
                .iter()
                .any(|row| row[320..600].iter().any(|p| p[0] > 200))
        );
        Ok(())
    }

    #[test]
    fn lens_shows_the_corner_pixel_once_per_toggle_not_per_key_repeat() -> Result<()> {
        let mut selector = Selector::new(&Meta {
            size: [320, 240],
            rotation: Rotation::R0,
            scale: Some(1.0),
            number: None,
            stable_id: None,
        });
        let mut src = SourceImage {
            width: 320,
            height: 240,
            rgba: [255, 255, 255, 255].repeat(320 * 240),
            dpi: None,
            icc: None,
            color_space: ColorSpace::Srgb,
        };
        let last = (320 * 240 - 1) * 4;
        src.rgba[last..].copy_from_slice(&[17, 31, 67, 255]);
        let mut dst = Pixmap::new(320, 240).unwrap();
        selector.input(Event::View {
            offset: [0.0; 2],
            units_per_pixel: [1.0; 2],
        })?;
        selector.input(Event::Pointer([320.0, 240.0]))?;
        for (pressed, visible) in [(true, true), (true, true), (false, true), (true, false)] {
            selector.input(Event::Key {
                key: Key::Lens,
                pressed,
            })?;
            draw(&mut dst.as_mut(), &src, &selector)?;
            // A magnified patch away from the cursor, not the original pixel.
            let magnified = dst.data()[..last]
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| **p == [17, 31, 67, 255])
                .count();
            if visible {
                assert!(magnified > 1);
            } else {
                assert_eq!(magnified, 0);
            }
        }
        Ok(())
    }

    #[test]
    fn only_verified_view_draws_and_zoom_matches_the_selected_pixel() -> Result<()> {
        let mut selector = Selector::new(&Meta {
            size: [64, 48],
            rotation: Rotation::R0,
            scale: None,
            number: None,
            stable_id: None,
        });
        let mut src = SourceImage {
            width: 64,
            height: 48,
            rgba: [255, 255, 255, 255].repeat(64 * 48),
            dpi: None,
            icc: None,
            color_space: ColorSpace::Srgb,
        };
        let pixel = (26 * 64 + 34) * 4;
        src.rgba[pixel..pixel + 4].copy_from_slice(&[17, 31, 67, 255]);
        let mut dst = Pixmap::new(160, 72).unwrap();
        assert!(draw(&mut dst.as_mut(), &src, &selector).is_err());
        assert!(dst.data().iter().all(|&v| v == 0));

        selector.input(Event::View {
            offset: [0.25, 0.5],
            units_per_pixel: [2.5, 1.5],
        })?;
        selector.input(Event::Pointer([80.25, 36.5]))?;
        selector.input(Event::Key {
            key: Key::Zoom,
            pressed: true,
        })?;
        draw(&mut dst.as_mut(), &src, &selector)?;
        // The marked pixel starts two pixels beyond (32,24) in both axes.
        let at = (68 * 160 + 132) * 4;
        assert_eq!(dst.data()[at..at + 4], [17, 31, 67, 255]);
        selector.input(Event::Pointer([132.0, 68.0]))?;
        selector.input(Event::Down)?;
        selector.input(Event::Pointer([155.25, 71.0]))?;
        selector.input(Event::Key {
            key: Key::Down,
            pressed: true,
        })?;
        assert_eq!(selector.input(Event::Up)?, Some([34, 26, 1, 1]));

        assert!(selector.input(Event::MappingLost).is_err());
        assert!(draw(&mut dst.as_mut(), &src, &selector).is_err());
        Ok(())
    }
}
