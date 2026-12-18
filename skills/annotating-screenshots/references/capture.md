# Capture a region for annotation

Prefer a supplied PNG. Capture is in development for CLI 0.6.0; CLI 0.5.0 suffices for [PNG annotation](../SKILL.md). Never capture a private screen automatically. Get explicit authorization for the display and area, including any repeat. OS permission is not user consent. A whole display may be in memory, but only selected pixels reach disk.

## Choose one method

- **User selects:** `markshot capture -o shot.png`. Drag either way on the frozen frame. Release to save without the cursor or controls. A click or zero-area drag keeps selection active. Esc cancels. `L` toggles the lens. Hold `Z` for 10x zoom, Shift for a square, or Cmd on macOS or Ctrl elsewhere to slow the pointer. Arrows or WASD move one frame pixel per press.
- **Known rectangle:** `markshot capture --region 40,60,320,96 -o shot.png`. On Linux, add `--allow-prompt` only with consent to open the portal. Use delivered frame pixels as viewed, not logical points, panel resolution or a resized preview. From the top left, count right and down. Give four integers `X,Y,W,H`: nonnegative origin, positive size. Right and bottom edges are excluded. The entire rectangle must fit one frame; no clipping or resizing.
- **Fresh content at the last successful rectangle:** `markshot capture --repeat -o next.png`. Do not combine with `--region` or `--display`. This checks display identity, frame dimensions, orientation and scale, not whether the same UI is still there. Missing, stale or unverifiable state fails. A success without verifiable identity clears the previous target. Never guess a replacement display.

## Check permissions first

On macOS and Windows, selection defaults to the display under the pointer when known, otherwise primary. Coordinates default to primary. `--display N` overrides either (1 is primary; numbers can change). `--region` and `--repeat` skip the selector and fail rather than requesting access.

- **macOS 14+:** Interactive selection may request permission. Coordinates and repeat require confirmed prior approval.
- **Windows 10 build 19041+:** Windows.Graphics.Capture (WGC) supports drag. Coordinates and repeat require build 20348+ and a positive programmatic capture grant Windows can confirm without prompting. Unpackaged executables often cannot confirm it. If unavailable, offer interactive drag instead.
- **Linux (X11 or Wayland):** The user approves one monitor through the XDG ScreenCast portal v3+. PipeWire must provide a readable 8-bit sRGB SDR buffer without the cursor. No `--display` or `--repeat`.

Linux drag alone requires an active, unlocked local login1 session and an unambiguous match to the approved monitor. Tell the user a faint grey pattern will briefly appear before selection. If the portal stream does not show it, selection stops. Only the selected area of the original frozen frame is saved, without the pattern. X11 needs one native X screen with RandR 1.3+. Wayland needs xdg-output, layer-shell and one seat with a pointer and keyboard.

If Linux drag is unsupported, offer coordinates with explicit permission to prompt: `markshot capture --region 40,60,320,96 --allow-prompt -o shot.png`. This skips placement checks, not monitor approval. Only Linux coordinate capture accepts `--allow-prompt`; without it, the command fails before opening the portal. Stop on denial or cancellation and ask for a PNG.

## Use the PNG, not the display coordinates

Choose a new output path. On exit 0, stdout is a JSON report, not an annotation spec:

```text
{"width":320,"height":96,"region":[40,60,320,96],"display":2,"scale":1.25}
```

`width` and `height` are PNG pixels. `region` locates the PNG in the frame. Here frame `[40,60]` becomes PNG `[0,0]`. Use `markshot grid shot.png -o grid.png` and read its labels directly. Never add the frame offset to an annotation.

`display` is the current number and `scale` is delivered pixels per logical unit. Either can be `null`. Known scale sets DPI to `72 * scale`, but inferred dpr rounds and clamps to 1 through 3. Pass a fractional scale explicitly (0.5 to 4), e.g. `markshot render shot.png --spec spec.json --dpr 1.25 -o out.png`. For unknown scale, follow [size and dpr](spec.md#size-and-dpr). Resume the [workflow](../SKILL.md#workflow) with `shot.png` as the original; see [tools](tools.md) and [warnings](warnings.md).

Exit 1 means failure. Malformed commands print usage; runtime errors print `error: capture: <reason>` on stderr. Cancellation and errors before saving leave the output and repeat state untouched. Read stderr before retrying: cleanup can fail, and a broken stdout can leave both PNG and repeat state saved with an incomplete report.
