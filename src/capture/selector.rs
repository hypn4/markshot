//! Selection lives on the delivered frame's pixel boundaries. Only the view and
//! the last physical pointer sample use overlay-local coordinates.

use super::{Meta, Region, Result};

const ZOOM: f64 = 10.0;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Key {
    Left,
    Right,
    Up,
    Down,
    Shift,
    Slow,
    Zoom,
    Lens,
    Escape,
}

#[derive(Clone, Copy)]
pub(super) enum Event {
    /// Native placement is verified. Units must match the backing pixmap.
    View {
        offset: [f64; 2],
        units_per_pixel: [f64; 2],
    },
    Pointer([f64; 2]),
    Down,
    Up,
    Key {
        key: Key,
        pressed: bool,
    },
    MappingLost,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) struct View {
    pub(super) offset: [f64; 2],
    pub(super) units_per_pixel: [f64; 2],
}

impl View {
    pub(super) fn project(self, point: [u32; 2]) -> [f64; 2] {
        [0, 1].map(|i| self.offset[i] + self.units_per_pixel[i] * f64::from(point[i]))
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent held keys and a latched lens toggle"
)]
#[derive(Clone)]
pub(super) struct Selector {
    pub(super) size: [u32; 2],
    pub(super) scale: f64,
    pub(super) lens: bool,
    view: Option<View>,
    pointer: Option<[f64; 2]>,
    // Once pointer and reticle diverge, resume at the reticle, not the OS cursor.
    relative: bool,
    position: [f64; 2],
    anchor: Option<[u32; 2]>,
    // The displacement of the magnified image, in unzoomed frame units.
    pan: Option<[f64; 2]>,
    shift: bool,
    slow: bool,
    lens_held: bool,
}

impl Selector {
    pub(super) fn new(meta: &Meta) -> Self {
        Self {
            size: meta.size,
            scale: meta.scale.unwrap_or(1.0),
            lens: false,
            view: None,
            pointer: None,
            relative: false,
            position: meta.size.map(|v| f64::from(v) / 2.0),
            anchor: None,
            pan: None,
            shift: false,
            slow: false,
            lens_held: false,
        }
    }

    pub(super) fn view(&self) -> Result<View> {
        let mut view = self.view.ok_or("overlay placement is not verified")?;
        if let Some(pan) = self.pan {
            for (i, delta) in pan.into_iter().enumerate() {
                view.offset[i] -= delta * view.units_per_pixel[i];
                view.units_per_pixel[i] *= ZOOM;
            }
        }
        Ok(view)
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "positions are bounded to the frame and rounded before conversion"
    )]
    fn boundary(&self) -> [u32; 2] {
        self.position.map(|v| v.round() as u32)
    }

    pub(super) fn cursor(&self) -> [u32; 2] {
        let point = self.boundary();
        if let Some(a) = self.anchor
            && self.shift
        {
            // Inscribe the square so an edge never crosses the pointer or frame.
            let side = a[0].abs_diff(point[0]).min(a[1].abs_diff(point[1]));
            return [0, 1].map(|i| {
                if point[i] < a[i] {
                    a[i] - side
                } else {
                    a[i] + side
                }
            });
        }
        point
    }

    pub(super) fn region(&self) -> Option<Region> {
        let [x, y] = self.anchor?;
        let [u, v] = self.cursor();
        Some([x.min(u), y.min(v), x.abs_diff(u), y.abs_diff(v)])
    }

    pub(super) fn input(&mut self, event: Event) -> Result<Option<Region>> {
        let result = self.apply(event);
        if result.is_err() {
            self.view = None;
            self.anchor = None;
        } else if self.pan.is_some() {
            self.keep_visible();
        }
        result
    }

    fn apply(&mut self, event: Event) -> Result<Option<Region>> {
        match event {
            Event::View {
                offset,
                units_per_pixel,
            } => {
                if !offset.into_iter().all(f64::is_finite)
                    || !units_per_pixel
                        .into_iter()
                        .all(|v| v.is_finite() && v > 0.0)
                {
                    return Err("invalid overlay transform".into());
                }
                let view = View {
                    offset,
                    units_per_pixel,
                };
                if self.view != Some(view) {
                    self.view = Some(view);
                    self.pointer = None;
                    self.relative = false;
                }
            }
            Event::MappingLost => return Err("overlay lost its display".into()),
            Event::Key {
                key: Key::Escape,
                pressed: true,
            } => return Err("cancelled".into()),
            _ if self.view.is_none() => return Err("overlay placement is not verified".into()),
            Event::Pointer(point) => self.move_pointer(point)?,
            Event::Down => self.anchor = Some(self.cursor()),
            Event::Up => {
                let region = self.region();
                self.anchor = None;
                return Ok(region.filter(|&[_, _, w, h]| w != 0 && h != 0));
            }
            Event::Key { key, pressed } => self.key(key, pressed),
        }
        Ok(None)
    }

    fn move_pointer(&mut self, point: [f64; 2]) -> Result<()> {
        // A button event may repeat the last physical sample after a zoom change.
        if self.pointer == Some(point) {
            return Ok(());
        }
        let view = self.view()?;
        self.relative |= self.slow && self.pointer.is_some();
        let speed = if self.slow { 0.25 } else { 1.0 };
        for i in 0..2 {
            let end = f64::from(self.size[i]);
            let absolute = (point[i] - view.offset[i]) / view.units_per_pixel[i];
            if !(0.0..=end).contains(&absolute.round()) {
                return Err("pointer is outside the captured display".into());
            }
            // A valid physical sample may move a nudged reticle against an
            // edge. Stop there without accumulating any overshoot.
            let value = if let Some(last) = self.pointer
                && self.relative
            {
                self.position[i] + (point[i] - last[i]) * speed / view.units_per_pixel[i]
            } else {
                absolute
            };
            self.position[i] = value.clamp(0.0, end);
        }
        // After moving a drag corner under magnification, the unzoomed
        // pointer no longer indicates that corner. Continue from it by delta.
        self.relative |= self.pan.is_some() && self.anchor.is_some();
        self.pointer = Some(point);
        Ok(())
    }

    fn key(&mut self, key: Key, pressed: bool) {
        match key {
            Key::Shift => self.shift = pressed,
            Key::Slow => self.slow = pressed,
            Key::Zoom => {
                if !pressed {
                    self.pan = None;
                } else if self.pan.is_none() {
                    // Fix the selected boundary in place, not the drag anchor.
                    self.pan = Some(self.cursor().map(|v| f64::from(v) * (ZOOM - 1.0)));
                }
            }
            Key::Lens => {
                if pressed && !self.lens_held {
                    self.lens = !self.lens;
                }
                self.lens_held = pressed;
            }
            Key::Escape => {}
            _ if !pressed => {}
            Key::Left => self.nudge(0, -1.0),
            Key::Right => self.nudge(0, 1.0),
            Key::Up => self.nudge(1, -1.0),
            Key::Down => self.nudge(1, 1.0),
        }
    }

    fn nudge(&mut self, axis: usize, by: f64) {
        let mut next = self.position;
        next[axis] = f64::from(self.cursor()[axis]) + by;
        if let Some(anchor) = self.anchor
            && self.shift
        {
            // Resize from the visible square, not the unconstrained pointer.
            let other = 1 - axis;
            let origin = f64::from(anchor[other]);
            let side = (next[axis] - f64::from(anchor[axis])).abs();
            next[other] = if next[other] < origin || anchor[other] == self.size[other] {
                origin - side
            } else {
                origin + side
            };
        }
        if (0..2).all(|i| (0.0..=f64::from(self.size[i])).contains(&next[i])) {
            self.position = next;
            self.relative = true;
        }
    }

    fn keep_visible(&mut self) {
        // Shift can change either coordinate without moving the pointer. Pan
        // both axes just far enough to show the actual constrained boundary.
        let cursor = self.cursor();
        if let Some(pan) = &mut self.pan {
            for i in 0..2 {
                let edge = f64::from(cursor[i]) * ZOOM;
                let min = edge - f64::from(self.size[i]);
                if !(min..=edge).contains(&pan[i]) {
                    pan[i] = pan[i].clamp(min, edge);
                    self.relative = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use markshot::image_io::{ColorSpace, SourceImage};

    use super::{Event, Key, Meta, Result, Selector};
    use crate::capture::{Rotation, frame};

    fn meta(size: [u32; 2]) -> Meta {
        Meta {
            size,
            rotation: Rotation::R90,
            stable_id: None,
            number: None,
            scale: None,
        }
    }

    fn key(key: Key, pressed: bool) -> Event {
        Event::Key { key, pressed }
    }

    fn mapped(size: [u32; 2]) -> Result<Selector> {
        let mut s = Selector::new(&meta(size));
        s.input(Event::View {
            offset: [0.25, 0.5],
            units_per_pixel: [1.25, 0.75],
        })?;
        Ok(s)
    }

    #[test]
    fn motion_after_zoom_release_continues_from_the_drag_corner() -> Result<()> {
        for shift in [false, true] {
            let mut s = Selector::new(&meta([800, 800]));
            s.input(Event::View {
                offset: [0.0; 2],
                units_per_pixel: [1.0; 2],
            })?;
            s.input(Event::Pointer([100.0; 2]))?;
            s.input(Event::Down)?;
            s.input(key(Key::Shift, shift))?;
            s.input(key(Key::Zoom, true))?;
            s.input(Event::Pointer([500.0; 2]))?;
            s.input(key(Key::Zoom, false))?;
            s.input(Event::Pointer([501.0; 2]))?;
            assert_eq!(s.input(Event::Up)?, Some([100, 100, 41, 41]));
        }
        Ok(())
    }

    #[test]
    fn zoom_release_reverse_corner() -> Result<()> {
        let mut s = mapped([4, 3])?;
        s.input(Event::Pointer([5.25, 2.75]))?;
        s.input(key(Key::Zoom, true))?;
        // The far edge is the zoom pivot. The opposite screen corner now maps
        // to (3.6, 2.7), which rounds to the same (4, 3) frame boundary.
        s.input(Event::Pointer([0.25, 0.5]))?;
        s.input(Event::Down)?;
        s.input(key(Key::Zoom, false))?;
        s.input(Event::Pointer([4.0, 2.0]))?;
        let selected = s.input(Event::Up)?;
        assert_eq!(selected, Some([3, 2, 1, 1]));

        let image = || {
            let mut rgba = [0, 0, 0, 255].repeat(12);
            rgba[44..].copy_from_slice(&[17, 31, 67, 255]);
            SourceImage {
                width: 4,
                height: 3,
                rgba,
                dpi: None,
                icc: None,
                color_space: ColorSpace::Srgb,
            }
        };
        let drag = frame::finish(meta([4, 3]), image(), selected.unwrap(), [0, 0, 4, 3])?;
        let coordinates = frame::finish(meta([4, 3]), image(), [3, 2, 1, 1], [0, 0, 4, 3])?;
        assert_eq!(drag.image.rgba, coordinates.image.rgba);
        assert_eq!(drag.image.rgba, [17, 31, 67, 255]);
        Ok(())
    }

    #[test]
    fn empty_drags_do_not_commit_or_keep_the_old_anchor() -> Result<()> {
        let mut s = mapped([20, 20])?;
        s.input(Event::Pointer([0.25, 0.5]))?;
        for end in [[0.25, 0.5], [0.25, 6.5], [10.25, 6.5]] {
            s.input(Event::Down)?;
            s.input(Event::Pointer(end))?;
            assert_eq!(s.input(Event::Up)?, None);
        }
        s.input(Event::Down)?;
        s.input(Event::Pointer([2.75, 3.5]))?;
        s.input(key(Key::Shift, true))?;
        assert_eq!(s.input(Event::Up)?, Some([4, 4, 4, 4]));
        Ok(())
    }

    #[test]
    fn button_positions_do_not_undo_nudges_or_zoom_release() -> Result<()> {
        let mut s = mapped([80, 80])?;
        let start = Event::Pointer([50.25, 30.5]);
        s.input(start)?;
        s.input(key(Key::Up, true))?;
        s.input(key(Key::Left, true))?;
        s.input(start)?;
        s.input(Event::Down)?;
        s.input(key(Key::Zoom, true))?;
        // Moving 25 by 15 overlay units at 10x advances two pixels on each axis.
        let end = Event::Pointer([74.0, 44.75]);
        s.input(end)?;
        s.input(key(Key::Right, true))?;
        s.input(key(Key::Down, true))?;
        s.input(key(Key::Zoom, false))?;
        s.input(end)?;
        assert_eq!(s.input(Event::Up)?, Some([39, 39, 3, 3]));
        Ok(())
    }

    #[test]
    fn slow_motion_accumulates_subpixel_steps() -> Result<()> {
        let mut s = mapped([80, 80])?;
        s.input(Event::Pointer([50.25, 30.5]))?;
        s.input(Event::Down)?;
        s.input(key(Key::Slow, true))?;
        for n in 1..=8 {
            let n = f64::from(n);
            s.input(Event::Pointer([50.25 + n * 1.25, 30.5 - n * 0.75]))?;
        }
        s.input(key(Key::Slow, false))?;
        s.input(Event::Pointer([60.25, 24.5]))?;
        assert_eq!(s.input(Event::Up)?, Some([40, 38, 2, 2]));
        Ok(())
    }

    #[test]
    fn motion_after_precision_adjustments_starts_at_the_adjusted_cursor() -> Result<()> {
        let mut s = mapped([80, 80])?;
        s.input(Event::Pointer([50.25, 30.5]))?;
        s.input(Event::Down)?;
        s.input(key(Key::Slow, true))?;
        s.input(Event::Pointer([60.25, 24.5]))?;
        s.input(key(Key::Slow, false))?;
        s.input(Event::Pointer([61.5, 24.5]))?;
        assert_eq!(s.input(Event::Up)?, Some([40, 38, 3, 2]));

        let mut s = mapped([80, 80])?;
        s.input(Event::Pointer([50.25, 30.5]))?;
        s.input(Event::Down)?;
        s.input(Event::Pointer([55.25, 35.0]))?;
        s.input(key(Key::Right, true))?;
        // A final vertical step must not reset the horizontal nudge.
        s.input(Event::Pointer([55.25, 35.75]))?;
        assert_eq!(s.input(Event::Up)?, Some([40, 40, 5, 7]));
        Ok(())
    }

    #[test]
    fn reaching_the_physical_edge_after_a_nudge_stops_at_the_frame_boundary() -> Result<()> {
        let mut s = mapped([80, 80])?;
        s.input(Event::Pointer([97.75, 59.0]))?;
        s.input(Event::Down)?;
        s.input(key(Key::Right, true))?;
        s.input(key(Key::Down, true))?;
        s.input(Event::Pointer([100.25, 60.5]))?;
        assert_eq!(s.input(Event::Up)?, Some([78, 78, 2, 2]));
        Ok(())
    }

    #[test]
    fn zoom_follows_the_constrained_corner_and_restores_the_free_corner() -> Result<()> {
        let mut s = mapped([80, 80])?;
        s.input(Event::Pointer([12.75, 8.0]))?;
        s.input(Event::Down)?;
        s.input(Event::Pointer([87.75, 15.5]))?;
        s.input(key(Key::Zoom, true))?;
        for (event, expected) in [
            (key(Key::Shift, true), [20, 20]),
            (key(Key::Shift, false), [70, 20]),
            (key(Key::Shift, true), [20, 20]),
            (key(Key::Left, true), [19, 19]),
            (key(Key::Up, true), [18, 18]),
            (key(Key::Left, true), [17, 17]),
        ] {
            s.input(event)?;
            assert_eq!(s.cursor(), expected);
            let [x, y] = s.view()?.project(expected);
            assert!((0.25..=100.25).contains(&x) && (0.5..=60.5).contains(&y));
        }
        assert_eq!(s.input(Event::Up)?, Some([10, 10, 7, 7]));
        Ok(())
    }

    #[test]
    fn arrows_resize_a_reverse_square_from_the_visible_corner() -> Result<()> {
        let mut s = mapped([80, 80])?;
        s.input(Event::Pointer([2.75, 8.0]))?;
        s.input(Event::Down)?;
        s.input(Event::Pointer([0.25, 7.25]))?;
        s.input(key(Key::Shift, true))?;
        s.input(key(Key::Left, true))?;
        assert_eq!(s.cursor(), [0, 8]);
        s.input(key(Key::Up, true))?; // Cannot expand beyond the left edge.
        assert_eq!(s.cursor(), [0, 8]);
        s.input(key(Key::Down, true))?;
        assert_eq!(s.input(Event::Up)?, Some([1, 9, 1, 1]));
        Ok(())
    }

    #[test]
    fn dragging_outside_the_frame_does_not_commit_a_clipped_crop() -> Result<()> {
        let mut s = mapped([4, 3])?;
        s.input(Event::Pointer([0.25, 0.5]))?;
        s.input(Event::Down)?;
        assert!(s.input(Event::Pointer([6.5, 2.0])).is_err());
        assert!(s.input(Event::Up).is_err());
        Ok(())
    }

    #[test]
    fn aborted_drag_cannot_publish() -> Result<()> {
        for event in [
            key(Key::Escape, true),
            Event::MappingLost,
            Event::View {
                offset: [0.0; 2],
                units_per_pixel: [1.0, 0.0],
            },
        ] {
            let mut s = mapped([20, 20])?;
            s.input(Event::Pointer([0.25, 0.5]))?;
            s.input(Event::Down)?;
            s.input(Event::Pointer([5.25, 2.75]))?;
            assert!(s.input(event).is_err());
            assert!(s.input(Event::Up).is_err());
        }
        Ok(())
    }
}
