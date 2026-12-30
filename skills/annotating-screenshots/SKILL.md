---
name: annotating-screenshots
description: Use when the user wants markshot CLI annotations on a screenshot or PNG (arrows, boxes, ovals, private-data blur, erase or redaction, highlights, spotlights, numbered counters or badges, text labels, lines or a crop), says only what the image is for (a how-to guide, a bug report, a version safe to publish), or changes earlier annotations, even without naming markshot. Not for installation-only help or image-format conversion.
compatibility: Requires the markshot CLI 0.5.0 or later (macOS, Linux or Windows) on PATH, a POSIX-style shell for the examples, and the ability to view PNG images.
metadata:
  cli: markshot
  version: "1.13"
---

# Annotating screenshots

`markshot` draws annotations on a PNG from a JSON spec. The same input, spec and binary always give the same PNG bytes, so you fix a render by editing values and rendering again.

```
markshot render <in.png> --spec <spec.json | -> -o <out.png>
markshot grid   <in.png> -o <grid.png> [--step N] [--region X,Y,W,H]
markshot schema        # every spec field, its range and default
```

If `markshot` is not on PATH, ask the user where it is installed, or offer to install it (https://github.com/hypn4/markshot#how-do-i-install-it); don't draw the annotations some other way. `markshot --version` must print 0.5.0 or later.

markshot annotates a PNG that already exists and takes no screenshots. If there is none, ask the user for one.

## Keep the image 1:1

- **Pixels:** the output has the input's width and height, or exactly the pixels inside `crop`. Never enlarge, shrink or resample the screenshot or the output, and never take the screenshot again at another scale. If its text is too small or blurry to read, say so in your reply.
- **`dpr`:** start every new spec with `"dpr": 1`, for a Retina capture too. It scales the marks, never the image; when they look thin or small, raise `size` ([Size and colour](#size-and-colour)).
- **The user asks for another image size or `dpr`:** use exactly that one.

## Workflow

Copy this checklist and tick it off:

```
- [ ] 1. Image size: echo '{"dpr": 1, "annotations": []}' | markshot render in.png --spec - -o /tmp/size.png   (prints width and height)
- [ ] 2. View in.png and write its plan, all five lines (Plan the image, below).
- [ ] 3. Locate each target. Unsure? markshot grid in.png -o grid.png, then read the labels; on a large screenshot add --region X,Y,W,H to cut out the part around the target, pixel for pixel.
- [ ] 4. Write the spec the plan describes, "dpr": 1 first, and render it from the ORIGINAL input to a new file.
- [ ] 5. View out.png at every target and read every warning. To check a target closely, cut it out with markshot grid out.png --region X,Y,W,H -o check.png: the lines show how much room is left.
- [ ] 6. Something off? Edit the stdout spec (Fixing a render, below) and render again from the original.
- [ ] 7. Hid something? Cut that part out as in step 5 to see that nothing of it is left, then delete the copies that still show it (size.png, grid.png).
```

## Plan the image

Write all five lines before the spec. The spec then draws what they name and nothing else.

```
Hide:  <private value, every copy of it>: <tool>, ... | none
Show:  whole page | crop to <part>; dim the rest: yes | no
Mark:  <target>: <tool>, ... | none
Order: 1 <target>, 2 <target>, ... | none
Words: "<label>" beside <target>, ... | none
```

- **The request names its marks** ("box Save", "an arrow to the total"): those marks are the plan. Use the table only for what the request leaves open.
- **The request says only what the image is for** ("make a guide", "show this bug", "I'm posting this"): decide every line from the table, and tell the user what you chose.
- **Something else looks worth marking or hiding:** leave it out of the image and mention it in your reply.
- **The user wants a change to an earlier render:** skip the plan and go to [Fixing a render](#fixing-a-render).

| Line | When | Use |
|---|---|---|
| Hide | a private value, and all four edges of its rect lie on one flat colour | `blur`: `rect`, `"mode": "erase"` |
| | a private value over anything else | `rect`: `"fill": "solid"`, `"color": "#000000"` |
| | the user asks for a blur or a mosaic by name, and it is no password, key or token | `blur`: `"mode": "gaussian"` or `"pixelate"` |
| Show | the user wants marks on the screenshot | the whole page |
| | a guide or a report figure about one panel, dialog or chart, or "only this part" | top-level `crop`: `[x, y, width, height]`, the whole panel with a small margin, and at least 60 px beyond every target that carries a badge, 110 px for a `size` 4 badge |
| | a guide, or one thing to see before everything else | dim the rest: `"spotlight": true` on every `rect` and `oval` in the Mark line; a `highlight` needs no dimming; when dimming alone is enough, Mark is `none` and the tool is a `spotlight`: `rect`, `shape`, top-level `spotlight_dim` |
| Mark | a control, field, row, column or panel | `rect`: `"fill": "outline"`, around the control and its label together |
| | one number, word, icon or link among other content, or "circle it" | `oval`: `around`, the target's box; `size` as below |
| | where one thing is on the page | `arrow`: `from` empty space, `to` the target's edge |
| | a sentence or phrase in running text | `highlight`: `from`, `to` through the middle of the line, one per line; `size` as below |
| | one thing that changes or leads to another | `arrow`: `from` the first, `to` the second; `via` takes it around content |
| | a gap, a size, an alignment or a division | `line`: `from`, `to`; both caps `"arrow"` to measure, drawn where the two things the user named face each other, with the length in points (image pixels, halved in a Retina capture); `dash` along a shared edge; no caps to divide |
| Order | steps, or several marks your reply refers to | `counter`: `at` the mark's edge, `"angle": "auto"`, which finds a side with room inside the crop or warns |
| Words | a few words would explain a mark, in Latin, Greek or Cyrillic letters | `text`: `at` (top-left corner) beside the mark, `text` |
| | the same, for readers of a script markshot can't draw, such as Korean | no `text`: a `counter` on each mark, and the words for each number in your reply |
| | the user asks for words on the image in such a script | `text` in short English, and say so in your reply |

Every tool's options and an example, and whole images for common purposes: [references/tools.md](references/tools.md).

### Size and colour

At `"dpr": 1` a `size` is a thickness in image pixels. Measure the capital letters of ordinary UI text, such as button and menu labels, with `grid --region`, and take every `size` from the nearer row:

| Capital letters | Marks and badges | `text` | `line` across a gap |
|---|---|---|---|
| 9 to 12 px tall | 2, the default | 2 | 1, or 0 for a gap under 12 px |
| 18 to 24 px tall, as in a Retina capture | 4 | 5 | 3, or 2 for a gap under 24 px |

- **`oval` with `around`:** leave `size` out, and markshot picks the thickest line that fits, up to `size` 2. In a Retina capture try `size` 4 first, and leave it out when the render warns that it could not fit.
- **`highlight` in running text:** the widest that is narrower than the line spacing, measured from baseline to baseline. `size` 0 to 4 are 14, 20, 28, 38 and 54 px wide, so lines 40 px apart take `size` 3.
- **`counter` in a dense table or list:** about half as tall as a row, all on the same side. `size` 0 to 4 are 22, 28, 36, 48 and 64 px. A numeric `angle` is the way the tail points: 180 puts the badge right of its mark, 0 left of it.
- **Colour:** the default red suits most screenshots. On a red or orange background use a hue that stands out from it, such as `#FFDC2C`.

Leave every other option at its default unless the request or the tool's page gives a reason to change it.

Pixels per `size` for every tool: [references/spec.md](references/spec.md).

## Coordinates

- Pixels of the input image; origin top-left, y grows down. A point is `[x, y]`, a rect `[x, y, width, height]`.
- Numbers read off `grid` labels are already image pixels: use them as they are. With `--region`, leave out `--step`: the default keeps the labels apart.
- For `around`, give the target's whole box, faint antialiased edges included. Read it off `grid --region`, then widen each side by 2 px, since a grid line can hide the outermost pixels. If the oval's line touches the target in step 5, widen the box; leave `seed` alone.
- A badge on an oval with `around`: render the oval without it, then add the badge to the stdout spec, `at` the left or right end of the oval's `rect` there. A badge that is already in the first spec takes the room the oval needs.
- Coordinates estimated on a downscaled view (many image viewers shrink large screenshots; compare the width you saw with step 1): add `"coords": {"space": "scaled", "width": W, "height": H}` with the size you saw. It converts the coordinates; the image keeps its size.
- Clipping, normalized coordinates, limits, draw order and dpr: [references/spec.md](references/spec.md).

## Fixing a render

`render` prints `{"width", "height", "dpr", "spec", "warnings"}`. That `spec` is fully resolved (ids, seeds, numbers, dpr and pixel coordinates are filled in), so edit only the values that are off and everything else stays identical.

When the user asks for a change to an earlier render, the edit is exactly what they asked for: those values change and every other value stays as it was. If the change causes a new problem (a bigger badge now covers a label, say), render it as asked anyway, then tell the user and name the edit that would fix it (e.g. `"angle": -45`).

- Render from the original input, never from the previous `out.png`, or the old annotations stay underneath.
- Keep the `dpr` of the earlier render, whatever it is: `"dpr": 1` is for new specs, and another value would resize every mark.
- Annotations skipped with a warning are not in the stdout spec; add them back with corrected values.
- An oval fitted with `around` comes back as a fixed `rect`, `size` and `seed`. To refit after an oval-fit warning, use the original `around` spec with `size` omitted. If editing the stdout spec, replace `rect` with the ORIGINAL target's `around`, then remove `size`; the fitted `rect` is not the target box. Restore the original seed choice too: leave `seed` out if the original omitted it, but keep a seed the original specified. Removing only `size` from a resolved `rect` does not run fitting again.
- A counter comes back as its rounded badge `center`. Before changing `size` or `angle`, use the original tail target `at` when available. If only the report survives, replace `center` with an estimated `at` from the stdout values:
  `at = center + 1.65 * R * (cos θ, sin θ)` with θ = `angle` in degrees (0 right, 90 down), R = D[`size`] / 2 * `dpr`, D = [22, 28, 36, 48, 64, 84, 112, 150]. For `"style": "circle"`, `at` = `center`.
  A report-only estimate can be 1 px off on each axis after rounding; it cannot guarantee exact target preservation.
- `fill_alpha` is listed only if you set it, so switching a rect's `fill` gives the new fill's default opacity.
- Give annotations an `id` so you can find them in the stdout spec.

An invalid spec exits with code 1, writes nothing, and prints `error: <path>: <message>`, e.g. `error: annotations[0].size: must be 0 to 7, got 9`. What each warning means: [references/warnings.md](references/warnings.md).

## Common mistakes

| Mistake | Fix |
|---|---|
| Coordinates read on a downscaled view used as pixels: annotations land up-left of the target or are "entirely outside" | Add `scaled` coords with the viewed size, or take positions from `grid` |
| Rendering onto the previous output | Always render from the original input |
| `-o` naming the input file: `error: --out: ...`, or, before CLI 0.8.0, a lost original without a warning | Write every render to a new file |
| A badge or label cut off at the edge of the `crop`; CLI 0.8.0 and later warn about it | Leave 60 px beyond a target with a badge, 110 px for a `size` 4 badge, and room for every label; place badges with `"angle": "auto"`, which stays inside the crop or warns |
| A private value under `gaussian` or `pixelate`: both are mixed from its pixels, so it can stay readable or be worked out | `erase`, or a black `solid` `rect` |
| A rect that hides something cut tight to the text | Leave a few pixels around it on every side |
| A grey, white or black highlighter on a mid or dark background renders navy | Keep `highlight`, not a filled rectangle. Pick a hue and tell the user the requested shade would render navy. |
| Putting a blur last to draw it on top | Blurs are always drawn first, under everything |
| A spotlight on the same area as a frame: a bright rim shows beside a hand-drawn line | One frame with `"spotlight": true` |
| An oval's `rect` set to the target's box, or guessed around it: the line crosses the target's corners or the text next to it | Give `around` (the target's box) instead of `rect` |
| Thin lines or small badges on a Retina capture | Raise `size` ([Size and colour](#size-and-colour)); `dpr` stays 1 and the image 1:1 |
| A `rect` without `fill` comes out hand-drawn | `"fill": "outline"` for a clean box |
| `error: PNG: Invalid PNG signature`: the input is a JPEG, WebP or HEIC | Convert it to PNG at the same pixel size and use that as the original |
