# Tools

Each example is a complete spec for an 800×600 screenshot with capital letters about 10 px tall, so its marks need no `size`; in a Retina capture take it from [Size and colour](../SKILL.md#size-and-colour). `markshot schema` lists every field, its range and its default. Which tool to use is decided in [Plan the image](../SKILL.md#plan-the-image); this page covers each tool's options.

## Contents

- [arrow: point at something](#arrow-point-at-something)
- [rect / oval: frame something](#rect--oval-frame-something)
- [blur: hide private data](#blur-hide-private-data)
- [highlight: mark text like a highlighter](#highlight-mark-text-like-a-highlighter)
- [spotlight: dim everything except an area](#spotlight-dim-everything-except-an-area)
- [counter: numbered step badges](#counter-numbered-step-badges)
- [line: a straight line](#line-a-straight-line)
- [text: a short label](#text-a-short-label)
- [Recipes: whole images for common purposes](#recipes-whole-images-for-common-purposes)

## arrow: point at something

`from` is the tail and `to` the tip. Start in empty space and end at the target's edge, so that the arrow covers no text.

| `style` | Use it for |
|---|---|
| `shaped` (default), a filled tapered arrow | pointing at one target; `variant` 0–3 picks the outline |
| `line`, a thin shaft with one head | linking two things, or a long or narrow path |
| `double`, a head at both ends | two things that affect each other |
| `sketch`, hand-drawn | a hand-drawn look, with `sketch` frames |

`via` is a point the arrow curves through. When `via` bends it strongly, a `shaped` arrow overshoots `to` slightly, so leave a few pixels of room past the target. To measure a gap, use a [line](#line-a-straight-line).

```json
{"dpr": 1, "annotations": [
  {"type": "arrow", "from": [120, 420], "to": [330, 260]},
  {"type": "arrow", "style": "sketch", "from": [700, 120], "to": [520, 220]},
  {"type": "arrow", "style": "line", "from": [420, 520], "to": [700, 420], "via": [620, 540]}
]}
```

## rect / oval: frame something

| `fill` | Use it for |
|---|---|
| `outline`, a clean border | any plain "box"; name it, since it is not the default |
| `sketch` (default), a hand-drawn border | a hand-drawn look the user asks for, and ovals that circle something |
| `semi`, a border plus a fill at `fill_alpha` (default 0.4) | tinting an area that stays readable |
| `solid`, an opaque box | hiding what is under it; `"color": "#000000"` redacts |

Shapes whose shorter side is 40 px or less get a plain border even with `sketch`. An oval is a squircle that touches the middle of each side of `rect`, fuller than a true ellipse.

To circle something, give the oval `around`: the target's box `[x, y, width, height]`, instead of `rect`. markshot then sizes the oval itself, so that its line, hand-drawn wobble included, clears the box and crosses as little nearby text and as few borders as it can; the stdout spec gives the `rect` it chose. Use `around` whenever the oval circles a target, and above all in dense lists, where a description line sits right under a toggle. In such a list the oval it picks can be long and run past a panel's edge; that is the room it found between the lines of text, so keep it rather than resizing the oval by hand, which brings the line back onto the text. Leave `seed` out, so that markshot picks a hand-drawn wobble that fits, and take `size` from [Size and colour](../SKILL.md#size-and-colour); the stdout spec records both. If no oval fits even without `size`, the render warns; then frame the target with a `rect` instead. Aim a badge at the oval's end, the left or right edge of the `rect` in the stdout spec, not at the target inside it. Give `rect` only to place an oval exactly, for example when editing an earlier render's stdout spec.

```json
{"dpr": 1, "annotations": [
  {"type": "rect", "rect": [80, 60, 260, 120], "fill": "outline"},
  {"type": "oval", "rect": [420, 60, 260, 120], "fill": "outline"},
  {"type": "oval", "around": [440, 330, 200, 40]},
  {"type": "rect", "rect": [80, 300, 260, 120], "fill": "semi", "color": "#2E7CF6"}
]}
```

`"spotlight": true` frames the target and dims everything else, the dimming ending exactly under the frame's line, hand-drawn or not. Use it instead of a separate spotlight on the same area, which would leave a bright rim beside a hand-drawn line. Several frames with `spotlight` cut one hole each in the same dimming.

```json
{"dpr": 1, "annotations": [
  {"type": "rect", "rect": [80, 60, 260, 120], "fill": "outline", "spotlight": true},
  {"type": "oval", "rect": [420, 260, 260, 120], "spotlight": true}
]}
```

## blur: hide private data

| `mode` | Use it for |
|---|---|
| `erase` | any private value whose rect has all four edges on one flat colour. It is painted from the colours along those edges only, so nothing of the value is left; `size` does nothing |
| `gaussian` (default) and `pixelate` | a blurred or mosaic look the user asks for by name. Both are mixed from the original pixels, so the value can stay readable, above all below the `size` of the other marks, or be worked out later: never for a password, key or token |

Over any other background, hide a private value with an opaque box: a `rect` with `"fill": "solid"` and `"color": "#000000"`.

`gaussian` is a smooth blur whose radius grows with `size`, clamped to `rect` so that adjacent UI does not bleed in; `pixelate` is a mosaic whose block size grows with `size`. Cover the whole value with a few pixels to spare on every side, and every other copy of it in the image. In a table hide cell by cell: the edges of a rect over a whole column cross the row lines. A blur always reads the original pixels, stays inside its `rect` and is drawn first, under every other annotation.

```json
{"dpr": 1, "annotations": [
  {"type": "blur", "rect": [100, 80, 300, 40], "mode": "erase"},
  {"type": "rect", "rect": [100, 160, 300, 40], "fill": "solid", "color": "#000000"},
  {"type": "blur", "rect": [100, 240, 300, 40], "mode": "pixelate"},
  {"type": "blur", "rect": [100, 320, 300, 40]}
]}
```

## highlight: mark text like a highlighter

`from`/`to` draws a straight stroke, `points` a polyline; a single point draws a dot. Run the stroke through the vertical middle of the text line, from its first letter to its last, with one `highlight` for each line of a wrapped sentence. Pick `size` by the line spacing ([pixels per size](spec.md#size-and-dpr)): a stroke wider than that covers parts of the lines above and below. The blend follows the background's brightness: multiply on light backgrounds, translucent on mid and dark ones. Pass the plain base colour (default `#FFF68D`), not a pre-darkened one. On mid and dark backgrounds the colour is drawn fully saturated, so grey, white or black come out navy there: pick a hue. `cap` picks the end shape: 0 round, 1 flat round, 2 notched, 3 double lobe (default).

```json
{"dpr": 1, "annotations": [
  {"type": "highlight", "from": [190, 100], "to": [566, 100], "size": 1},
  {"type": "highlight", "from": [86, 124], "to": [290, 124], "size": 1},
  {"type": "highlight", "points": [[100, 300], [250, 320], [400, 300]], "color": "#A6F68D", "size": 4}
]}
```

## spotlight: dim everything except an area

For an area that matters and gets no frame. The whole image is dimmed with black at the top-level `spotlight_dim` (default 0.214; try 0.4 for a stronger effect), and every spotlight cuts a hole in it. Overlapping holes merge. `shape` is `rect` (rounded, the default) or `oval`; `size` sets the border width, `0` for no border. A spotlight entirely outside the image is skipped, and then nothing is dimmed. To frame a target with a `rect` or `oval` and dim the rest, set `"spotlight": true` on the frame instead (see [rect / oval](#rect--oval-frame-something)).

```json
{"dpr": 1, "spotlight_dim": 0.4, "annotations": [
  {"type": "spotlight", "rect": [250, 180, 300, 160]},
  {"type": "spotlight", "rect": [600, 400, 120, 120], "shape": "oval", "size": 0}
]}
```

## counter: numbered step badges

| `style` | Use it for |
|---|---|
| `bubble` (default), a rounded tail | a step, beside its target |
| `pin`, a pointed tail | one exact spot, such as a point on a chart or map |
| `circle`, no tail, centred on `at` | a badge centred on a frame's corner, with `ring`; on the middle of an edge it would hide that side of the frame |

`at` is the point the badge's tail marks; the badge sits 1.65 radii away, opposite the tail. `angle` is the tail's direction in degrees: 0 right, 90 down, 135 down-left (the default). `center` places the badge itself instead of `at`. `number` defaults to one more than the largest so far. The badge diameter for `size` 0–7 is 22, 28, 36, 48, 64, 84, 112, 150 px. `"ring": true` adds a white ring outside the badge, a twelfth of its diameter wide: use it when a badge sits on a frame line or on a background of its own colour, for example a `circle` centred on a box's corner.

Long numbers shrink inside the circular body; increasing the badge's `size` also scales its base text, so choose `size` for the badge's footprint, not as a workaround for overflowing digits. Clipping checks include the tail and white ring. A visible tail or ring is kept even when the circle is off-image, with a clipping warning.

To keep a badge off the thing it points at, aim the tail from the empty side: a badge left of a box points right with `"angle": 0`. The badge needs about 2.65 radii of free space on that side (48 px at `size` 2, 85 px at `size` 4), plus the ring if enabled. When you are not sure which side is free, use `"angle": "auto"`: markshot tries 24 directions, preferring ones whose complete bounds fit inside the image or crop and clear other annotation bounds, then the calmest pixels. If none fits, it warns and draws the best-effort result without changing `size`. Retry from the original `at` and `"angle": "auto"` spec with a smaller size or more room. If only the report survives, recover `at` from `center` [before resizing](../SKILL.md#fixing-a-render), then set `"angle": "auto"`; the numeric resolved angle alone does not run placement again.

```json
{"dpr": 1, "annotations": [
  {"type": "counter", "at": [200, 200]},
  {"type": "counter", "at": [400, 200], "angle": 90, "style": "pin"},
  {"type": "counter", "at": [400, 400], "angle": "auto"},
  {"type": "counter", "center": [600, 200], "style": "circle", "number": 7},
  {"type": "counter", "center": [120, 300], "style": "circle", "ring": true}
]}
```

## line: a straight line

| To show | Fields |
|---|---|
| a gap or a size | `"arrow"` for both caps, from edge to edge, `size` from [Size and colour](../SKILL.md#size-and-colour) |
| an alignment | `"dash": true` just outside the shared edge, so that it covers no text, running a little past both things |
| a division | no caps |
| two end points | `"bullet"` for both caps |

Each cap is `none` (default), `arrow` or `bullet`. To point at something, use an [arrow](#arrow-point-at-something). To compare two gaps, draw one line across each. Put it where its label has empty space beside it. Give a length in points, since design tools count in those: the image pixels, or half of them in a Retina capture.

```json
{"dpr": 1, "annotations": [
  {"type": "line", "from": [300, 180], "to": [460, 180], "start_cap": "arrow", "end_cap": "arrow", "size": 1},
  {"type": "text", "at": [354, 144], "text": "160 pt"},
  {"type": "line", "from": [100, 300], "to": [700, 300], "dash": true},
  {"type": "line", "from": [100, 420], "to": [700, 420], "start_cap": "bullet", "end_cap": "bullet"}
]}
```

## text: a short label

`at` is the top-left corner of the text's box; `\n` starts a new line. `size` 0–7 picks 10, 12, 14, 16, 20, 24, 32 or 40 px.

| `style` | Use it for |
|---|---|
| `label` (default), white or black text on a rounded plate in `color` | most labels, since it reads on any background |
| `plain`, text in `color` with a contrasting halo | a spot where a plate would cover something |

Keep labels to a few words, and pair one with a counter or arrow rather than covering the target. Only Latin, Greek and Cyrillic characters can be drawn; any other script, such as Korean, is an error at `text`. When the user asks for such words on the image, draw a short English version and say so. In a guide, number the marks with `counter` and explain each number in your reply.

```json
{"dpr": 1, "annotations": [
  {"type": "text", "at": [100, 100], "text": "Select Allow"},
  {"type": "text", "at": [100, 200], "text": "Then press Save", "style": "plain", "color": "#2E7CF6"}
]}
```

## Recipes: whole images for common purposes

Each recipe is a filled-in plan and its spec. Keep the structure and replace the targets. The labels are for readers of English; for a script markshot can't draw, follow the Words lines of the plan table instead.

### A guide for one panel

```text
Hide:  none
Show:  crop to the panel; dim the rest: yes
Mark:  Show previews row: rect, Sound row: rect, Save button: rect
Order: 1 Show previews row, 2 Sound row, 3 Save button
Words: none
```

```json
{"dpr": 1, "crop": [60, 40, 700, 560], "annotations": [
  {"type": "rect", "id": "previews", "rect": [198, 164, 420, 56], "fill": "outline", "spotlight": true},
  {"type": "rect", "id": "sound", "rect": [198, 262, 420, 64], "fill": "outline", "spotlight": true},
  {"type": "rect", "id": "save", "rect": [472, 422, 136, 68], "fill": "outline", "spotlight": true},
  {"type": "counter", "id": "step-1", "at": [196, 192], "angle": "auto"},
  {"type": "counter", "id": "step-2", "at": [196, 294], "angle": "auto"},
  {"type": "counter", "id": "step-3", "at": [470, 456], "angle": "auto"}
]}
```

### A screenshot safe to publish

```text
Hide:  e-mail address: erase, avatar: black rect
Show:  whole page; dim the rest: yes
Mark:  status column: rect
Order: none
Words: none
```

These coordinates were read off a 400×300 view of the 800×600 screenshot, hence `scaled`.

```json
{"dpr": 1, "coords": {"space": "scaled", "width": 400, "height": 300}, "annotations": [
  {"type": "rect", "id": "avatar", "rect": [18, 18, 44, 44], "fill": "solid", "color": "#000000"},
  {"type": "blur", "id": "email", "rect": [72, 42, 130, 18], "mode": "erase"},
  {"type": "rect", "id": "status", "rect": [290, 96, 80, 144], "fill": "outline", "spotlight": true}
]}
```

### A bug report

```text
Hide:  none
Show:  whole page; dim the rest: no
Mark:  header total: oval, footer total: oval
Order: none
Words: "Totals differ" beside the footer total
```

```json
{"dpr": 1, "annotations": [
  {"type": "oval", "id": "header-total", "around": [598, 228, 100, 28]},
  {"type": "oval", "id": "footer-total", "around": [598, 362, 100, 28]},
  {"type": "text", "id": "note", "at": [460, 364], "text": "Totals differ"}
]}
```

### One control changes another

```text
Hide:  none
Show:  whole page; dim the rest: no
Mark:  Show weather row: rect, weather widget: rect, row to widget: line arrow
Order: none
Words: "Off hides this" beside the widget
```

```json
{"dpr": 1, "annotations": [
  {"type": "rect", "id": "toggle", "rect": [50, 192, 298, 56], "fill": "outline"},
  {"type": "rect", "id": "widget", "rect": [492, 192, 256, 216], "fill": "outline"},
  {"type": "arrow", "id": "effect", "style": "line", "from": [352, 220], "to": [488, 260]},
  {"type": "text", "id": "note", "at": [492, 418], "text": "Off hides this"}
]}
```
