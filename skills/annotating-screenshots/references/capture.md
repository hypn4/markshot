# Capture a region for annotation

Prefer a supplied PNG. Capture is in development for CLI 0.6.0; CLI 0.5.0 suffices for [PNG annotation](../SKILL.md). Never capture a private screen automatically. Get explicit authorization for the display and area, including any repeat. OS permission is not user consent. A whole display may be in memory, but only selected pixels reach disk.

## Choose one unattended mode

Use only `--region` or `--repeat` on macOS or Windows. A missing or conflicting mode prints usage. Never run `--interactive` or `--allow-prompt`, even as a fallback. If you cannot confirm permission or the target, stop and ask for a PNG. Do not switch modes or displays.

- **Known rectangle:** `markshot capture --region 40,60,320,96 -o shot.png`. Defaults to the primary display. `--display N` selects a display (1 is primary; numbers can change). Use delivered frame pixels as viewed, not logical points, panel resolution or a resized preview. From the top left, count right and down. Give four integers `X,Y,W,H`: nonnegative origin, positive size. Right and bottom edges are excluded. The entire rectangle must fit one frame.
- **Fresh content at the last successful rectangle:** `markshot capture --repeat -o next.png`. Do not combine with `--region` or `--display`. This checks display identity, frame dimensions, orientation and scale, not whether the same UI is still there. Missing, stale or unverifiable state fails. A success without verifiable identity clears the previous target.

Both modes require prior approval and fail rather than prompting. macOS requires 14+. Windows requires build 20348+ and a programmatic capture grant Windows can confirm without prompting. Unpackaged executables often cannot confirm it.

## Human use only

The user can run `markshot capture --interactive -o shot.png` themselves to drag on a frozen frame. Release to save or press Esc to cancel. This may request permission.

Linux capture always requires a person to approve a monitor through the portal. Only Linux `--region` accepts `--allow-prompt`; without it, coordinate capture fails before opening the portal. No `--display` or `--repeat`. Ask for a PNG.

## Use the PNG, not the display coordinates

Choose a new output path. On exit 0, stdout is a JSON report, not an annotation spec:

```text
{"width":320,"height":96,"region":[40,60,320,96],"display":2,"scale":1.25}
```

`width` and `height` are PNG pixels. `region` locates the PNG in the frame. Here frame `[40,60]` becomes PNG `[0,0]`. Use `markshot grid shot.png -o grid.png` and read its labels directly. Never add the frame offset to an annotation.

`display` is the current number and `scale` is delivered pixels per logical unit. Either can be `null`. Known scale sets DPI to `72 * scale`, but inferred dpr rounds and clamps to 1 through 3. Pass a fractional scale explicitly (0.5 to 4), e.g. `markshot render shot.png --spec spec.json --dpr 1.25 -o out.png`. For unknown scale, follow [size and dpr](spec.md#size-and-dpr). Resume the [workflow](../SKILL.md#workflow) with `shot.png` as the original; see [tools](tools.md) and [warnings](warnings.md).

Exit 1 means failure. Malformed commands print usage; runtime errors print `error: capture: <reason>` on stderr. Stop and ask for a PNG rather than retrying. Check stderr: cleanup can fail, and a broken stdout can leave both PNG and repeat state saved with an incomplete report.
