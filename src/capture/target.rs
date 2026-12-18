use super::{Display, Meta, Mode, Record, Region, Request, Result, frame};

pub(super) struct Target {
    /// Index in the adapter's original enumeration, not the public display number.
    pub(super) index: usize,
    pub(super) meta: Meta,
    pub(super) region: Option<Region>,
}

fn layout_key(display: &Display) -> (bool, i32, i32, Option<&str>) {
    let [left, top] = display.origin;
    (
        !display.primary,
        top,
        left,
        display.meta.stable_id.as_deref(),
    )
}

/// Number a snapshot without rearranging the adapter's native handles.
pub(super) fn resolve(
    req: &Request,
    displays: &[Display],
    saved: Option<&Record>,
) -> Result<Target> {
    let repeat = if req.mode == Mode::Repeat {
        if req.display.is_some() {
            return Err("cannot override the saved display".to_owned());
        }
        Some(saved.ok_or("no saved capture to repeat")?)
    } else {
        None
    };
    let use_pointer = req.mode == Mode::Drag && displays.iter().any(|d| d.pointer);
    let mut order: Vec<_> = (0..displays.len()).collect();
    order.sort_unstable_by_key(|&i| layout_key(&displays[i]));
    let mut matches = order.iter().enumerate().filter(|&(rank, &i)| {
        let display = &displays[i];
        if let Some(record) = repeat {
            display.meta.stable_id.as_deref() == Some(&record.stable_id)
        } else if let Some(number) = req.display {
            rank + 1 == number as usize
        } else if use_pointer {
            display.pointer
        } else {
            display.primary
        }
    });
    let (rank, &index) = matches.next().ok_or("requested display is unavailable")?;
    let selected = &displays[index];
    if matches.next().is_some()
        || displays.iter().enumerate().any(|(i, d)| {
            i != index
                && (layout_key(d) == layout_key(selected)
                    || (selected.meta.stable_id.is_some()
                        && d.meta.stable_id == selected.meta.stable_id))
        })
    {
        return Err("requested display is ambiguous".to_owned());
    }

    let mut meta = selected.meta.clone();
    meta.number = Some(u32::try_from(rank + 1).map_err(|_| "too many displays")?);
    let region = if let Some(record) = repeat {
        if meta.size != record.size
            || meta.rotation != record.rotation
            || meta.scale != Some(record.scale)
        {
            return Err("saved display size, rotation or scale has changed".to_owned());
        }
        record.validate()?;
        Some(record.region)
    } else if let Mode::Region(r) = req.mode {
        frame::validate(r, meta.size)?;
        Some(r)
    } else {
        frame::rgba_len(meta.size)?;
        None
    };
    Ok(Target {
        index,
        meta,
        region,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::Rotation;

    fn display(id: &str, origin: [i32; 2]) -> Display {
        Display {
            meta: Meta {
                size: [4, 3],
                rotation: Rotation::R90,
                stable_id: Some(id.to_owned()),
                number: None,
                scale: Some(1.25),
            },
            primary: false,
            pointer: false,
            origin,
        }
    }

    fn request(mode: Mode) -> Request {
        Request {
            mode,
            display: None,
            allow_prompt: false,
        }
    }

    fn saved() -> Record {
        Record {
            stable_id: "B".to_owned(),
            size: [4, 3],
            rotation: Rotation::R90,
            scale: 1.25,
            region: [3, 2, 1, 1],
        }
    }

    #[test]
    fn repeat_tracks_identity() -> Result<()> {
        let repeat = request(Mode::Repeat);
        let saved_b = saved();
        let mut reordered = [display("B", [-4, 0]), display("A", [0, 0])];
        reordered[1].primary = true;
        let only_a = [reordered[1].clone()];
        assert_eq!(
            resolve(&repeat, &reordered, Some(&saved_b))?.meta.number,
            Some(2)
        );
        assert!(resolve(&repeat, &only_a, Some(&saved_b)).is_err());
        let target = resolve(&repeat, &reordered, Some(&saved_b))?;
        assert_eq!(target.index, 0);
        assert_eq!(target.meta.stable_id.as_deref(), Some("B"));
        assert_eq!(target.region, Some([3, 2, 1, 1]));

        reordered.swap(0, 1);
        reordered[0].primary = false;
        reordered[1].primary = true;
        let moved = resolve(&repeat, &reordered, Some(&saved_b))?;
        assert_eq!(moved.index, 1);
        assert_eq!(moved.meta.number, Some(1));
        Ok(())
    }

    #[test]
    fn repeat_rejects_unverifiable_or_changed_geometry() {
        let repeat = request(Mode::Repeat);
        let saved_b = saved();
        let original = display("B", [0, 0]);
        for (size, rotation, scale) in [
            ([5, 3], Rotation::R90, Some(1.25)),
            ([4, 3], Rotation::R270, Some(1.25)),
            ([4, 3], Rotation::R90, Some(1.5)),
            ([4, 3], Rotation::R90, None),
        ] {
            let mut changed = original.clone();
            changed.meta.size = size;
            changed.meta.rotation = rotation;
            changed.meta.scale = scale;
            assert!(resolve(&repeat, &[changed], Some(&saved_b)).is_err());
        }
        let displays = [original, display("B", [-4, 0])];
        assert!(resolve(&repeat, &displays, Some(&saved_b)).is_err());
        assert!(resolve(&repeat, &displays[..1], None).is_err());
        let stale = Record {
            region: [3, 2, 2, 1],
            ..saved_b
        };
        assert!(resolve(&repeat, &displays[..1], Some(&stale)).is_err());
    }

    #[test]
    fn numbered_selection_uses_layout_not_native_enumeration() -> Result<()> {
        let mut displays = [
            display("C", [-1, -3]),
            display("B", [0, -4]),
            display("A", [0, -4]),
            display("D", [0, 0]),
            display("E", [-4, -4]),
        ];
        displays[3].primary = true;
        displays[0].pointer = true;
        let mut req = request(Mode::Drag);
        assert_eq!(resolve(&req, &displays, None)?.index, 0);
        req.mode = Mode::Region([0, 0, 1, 1]);
        assert_eq!(resolve(&req, &displays, None)?.index, 3);
        for (number, index) in [(1, 3), (2, 4), (3, 2), (4, 1), (5, 0)] {
            req.display = Some(number);
            assert_eq!(resolve(&req, &displays, None)?.index, index);
        }
        for number in [0, 6] {
            req.display = Some(number);
            assert!(resolve(&req, &displays, None).is_err());
        }
        req.display = Some(1);
        req.mode = Mode::Region([4, 0, 1, 1]);
        assert!(resolve(&req, &displays, None).is_err());

        // Without the stable IDs, neither monitor at [0, -4] has a unique rank.
        displays[1].meta.stable_id = None;
        displays[2].meta.stable_id = None;
        req.mode = Mode::Drag;
        for number in [3, 4] {
            req.display = Some(number);
            assert!(resolve(&req, &displays, None).is_err());
        }
        Ok(())
    }

    #[test]
    fn drag_falls_back_only_if_pointer_is_unavailable() -> Result<()> {
        let mut displays = [display("A", [0, 0]), display("B", [4, 0])];
        let req = request(Mode::Drag);
        assert!(resolve(&req, &displays, None).is_err());
        displays[0].primary = true;
        assert_eq!(resolve(&req, &displays, None)?.index, 0);
        displays[0].pointer = true;
        displays[1].pointer = true;
        assert!(resolve(&req, &displays, None).is_err());
        Ok(())
    }
}
