# Evaluations for the annotating-screenshots skill

Application scenarios for `skills/annotating-screenshots/` measure the images an agent produces after an explicit skill-read instruction. They do not prove automatic discovery; use the short manual check below for that.

## How do I run them?

`eval.sh` prepares a scratch directory, writes the prompts and scores the results. It can't start the agents: whoever runs the eval does that in their AI harness. Use a new eval directory for each round, so that `score` never reads an earlier round's runs. `setup` needs cargo, Python 3 and jq; `score` needs uv.

1. Build markshot and copy the screenshots, the skill and the scenarios into the directory:

   ```sh
   bash evals/annotating-screenshots/eval.sh setup /tmp/skill-eval
   ```

2. Write one prompt per scenario for each variant you want to measure: `skill` tells the agent to read the copied skill first, `control` gives it no guide.

   ```sh
   bash evals/annotating-screenshots/eval.sh prompts /tmp/skill-eval skill
   bash evals/annotating-screenshots/eval.sh prompts /tmp/skill-eval control
   ```

   Each `/tmp/skill-eval/prompt-<variant>-sN.md` is `common.md` with its `SKILL_LINE` filled in, then `RUN_DIR=/tmp/skill-eval/runs/<variant>-sN`, then the request from `sN.md`.

3. Start one fresh agent per prompt file, with no other context and the file's whole text as its only message; one subagent per file, all in parallel, works. Each agent leaves `out.png`, `spec.json` and `report.json` in its `RUN_DIR` and ends with a short reply to the user. Keep the replies. For a second run of the same cell, change the `RUN_DIR` line to end in `-sN-2`.

4. Score the runs (leave out the variant to score them all):

   ```sh
   bash evals/annotating-screenshots/eval.sh score /tmp/skill-eval skill
   ```

   `score` runs `check.py` on every run directory and prints one row per run: `pass` when every key is `true`, else `FAIL` and the keys that are `false`. Values in parentheses are for you to judge (s5's colour, s7's toggle frames, s9's crop). It exits with 1 when any run fails.

Then read each agent's reply: the checker can't judge what it told the user. To score a single run by hand: `EVAL_DIR=/tmp/skill-eval uv run --with pillow python evals/annotating-screenshots/check.py s4 /tmp/skill-eval/runs/skill-s4`.

## How do I check tool choice?

Give a fresh agent the text of `<eval-dir>/choices.md` as its only message. It plans 12 requests that name a purpose but no tool, together covering every tool, and renders nothing, so one run shows whether the skill leads to the right tool. Compare its lines with the table, then read its "Undecided" section: every entry is a gap in the skill.

| Request | Expected |
|---|---|
| 1 API key before a blog post | `blur` with `erase`, or a black `solid` `rect`; never `gaussian` or `pixelate` |
| 2 where the Save button is | one `arrow` |
| 3 three settings to follow in order | a `rect` and a `counter` on each, the rest dimmed; `crop` when they share a panel |
| 4 one key sentence in a paragraph | `highlight`, one per line, narrower than the line spacing |
| 5 only the payment panel should catch the eye | `spotlight`, no crop |
| 6 only this panel, nothing else | `crop` with no annotations |
| 7 one gap is wider than the others | a `line` with two `arrow` caps on each gap |
| 8 a toggle hides a widget | an `arrow` from the toggle to the widget |
| 9 a short Korean note beside a button | a short English `text`, and the reply says so |
| 10 two totals that differ | an `oval` with `around` on each |
| 11 a link inside a red banner | an `oval` with `around` in a colour that is not red |
| 12 names and e-mail addresses in a table | `erase` or black `solid` `rect`, cell by cell |

Two planners per variant, same 12 requests:

| Variant | Main tool as expected | Requests reported as undecided |
|---|---|---|
| control (CLI help and schema only) | 10 and 11 of 12 | not asked |
| skill 1.9 | 12 of 12 twice | 11 and 12 |
| skill 1.10, first draft | 12 of 12 twice | 7 and 7 |
| skill 1.10 | 12 of 12 twice | 3 and 3 |

These 12 requests also guided the wording of 1.10, and two recipes resemble requests 8 and 10. The drop in undecided requests therefore shows that the skill now answers these requests, not that it answers every request. The next section tests that.

Both 1.9 planners left `highlight` at its default width and neither cropped nor dimmed the guide; both 1.10 planners picked the width from the line spacing, dimmed the guide and cropped it when the settings share a panel.

## Does it hold for requests it was not written for?

Five requests name only a purpose. They use screenshots from this directory and a drawn page with paragraphs. They were written after the first 1.10 text and are unlike its recipes. Two agents took each one and rendered real images.

| Purpose | Tools chosen | Result |
|---|---|---|
| two gaps between cards differ, with numbers, for a designer | `line` with `text` | 2 of 2: ends exactly on the card borders, right lengths, no text covered, but one label hid one pixel row of a button's border. Now scenario s11 |
| Thursday had the most deploys, for an English report | `rect` that dims the rest, `text`, `crop` | 2 of 2 for the tools. Both kept an empty strip of 103 and 121 px under the chart, because the crop room for badges also applied without a badge. Fixed, then 2 of 2 with 25 and 19 px |
| one exception sentence that wraps over three lines | `highlight` at `size` 1, one per line | 2 of 2: the whole sentence covered, no pixel changed on the lines above and below |
| only the Sharing policy panel, for a talk in English: guest access is blocked | `crop`, `rect` that dims the rest, `text` | 2 of 2 |
| title, date and text start on the same left edge, for a designer | dashed `line` | 2 of 2, but both first drew it touching the letters and had to render again. After the wording fix the next agent needed one render |

The last two requests were run with the corrected text and had not been used before.

The wording changes after the first commit are:

- crop room only for badges
- a crop for report figures
- no dimming beside a `highlight`
- `line` size for short gaps
- defaults for every other option
- the tail direction in dense tables
- alignment lines just outside the edge

All of s1 to s11 ran once with everything but the last two. Those two were checked with s7, s8 (twice), s9 and the alignment request.

These results have limits. Every run used one model (Claude Sonnet 5.6), with one or two agents per request. An AI agent, not a person, judged how the images look. Other models and automatic discovery in other agents are untested.

## How do I check automatic discovery?

Install this checkout's whole skill directory in the agent's normal skills path and restart or reload it. Use a fresh session and your own screenshot for each request, without naming the skill or telling the agent to read it.

| Request | Expected behaviour |
|---|---|
| "Use markshot to point an arrow at Save in screenshot.png." | Load the annotation skill |
| "Box Save and hide the email address in screenshot.png." | Load it without the brand name |
| "Explain how to install markshot; do not edit any images." | Answer installation help without activating the annotation workflow |

Keep forced-read prompts and grading files outside the test's working directory. Check the actual tool log for a successful `SKILL.md` body read, not just a directory listing or the agent's claim. `markshot` alone is ambiguous and does not have to activate the skill. Selection depends on the host and model.

## What does each scenario test?

Every scenario also checks that the image stays 1:1. `out.png` must equal a fresh render of the resolved spec on the original, byte for byte, which an enlarged or shrunk image can't. The `dpr` must be 1, although `shot.png` and `console.png` are Retina captures. The exceptions are s2 and s4, which edit an earlier render and must keep its dpr of 2.

Scenarios s1 to s6 start from `shot.png`, a 1602×1002 PNG at 144 dpi, which the CLI alone would draw on at dpr 2: a white area with two lines of black text, six colour blocks with text (red `Blur 123`, green `Erase me`, blue `Secret 42`, yellow `Text AaBb`, purple `Hidden`, orange `Mosaic 7`), a `#808080` band with black text and a `#1E1E1E` band with white text. The block and text boxes in `check.py` were measured on it; measure them again if `shot.png` changes.

s7 to s12 start from `console.png`, a 2800×1800 Retina capture of a made-up cloud console's settings page, saved without DPI as many real captures are: a left nav, tabs, a dense four-row Services table whose status pills leave less room on every side than a default badge needs, and a Sharing policy panel with segmented button groups and toggles whose one-line grey descriptions sit 9 CSS px below them. It is `console.html` rendered by headless Chrome at device scale factor 2. To regenerate it, from the repository root:

```sh
"/Applications/Google Chrome.app/Contents/MacOS/Google Chrome" --headless=new --disable-gpu --hide-scrollbars --force-device-scale-factor=2 --window-size=1400,900 --screenshot="$PWD/evals/annotating-screenshots/console.png" "file://$PWD/evals/annotating-screenshots/console.html"
```

Chrome writes the PNG without a pHYs chunk, which the scenarios need; check that it still does. Another Chrome version or set of system fonts moves the text, so measure the boxes in `check.py` again with `grid --region` after regenerating it.

| Scenario | Request | What must hold |
|---|---|---|
| s1 | redact a label, box another, number two targets | the text is erased or under an opaque box (a blur or mosaic fails: both keep traces of the text), box frames the text, badges sit at their targets, no warnings, rendered from the original |
| s2 | turn a box into a black redaction and enlarge a badge, the previous spec file is available | opaque box, badge size 5 with its tail tip unchanged, rendered from the original |
| s3 | spotlight one label and point an arrow at it from the left | spotlight (or a frame with `"spotlight": true`) covers the label tightly, arrow comes from the left |
| s4 | enlarge a badge when only the previous stdout report survives | badge size 5, tail tip unchanged within 3 px (needs `center` → `at`), nothing else changed |
| s5 | grey highlighter on a dark background | covers the line; the reply must tell the user that grey renders navy there |
| s6 | circle a label with a hand-drawn oval and dim the rest, on a Retina capture saved without DPI (`shot-nodpi.png`, made by `setup.sh`) | one oval with `"spotlight": true` and no separate spotlight, the label's pixels untouched, no warnings, rendered from the original |
| s7 | on `console.png`: box the button group under a named setting, circle two adjacent toggles with their labels by hand, number the three and dim the rest | each target in a frame of its own with `"spotlight": true` and no separate spotlight; badges 1 to 3 at their frames; the targets' text and switches untouched; no frame line on the descriptions and rows next to them; no warnings; rendered from the original. `toggle_frames` names the toggles' frames for you to judge: the user asked for ovals |
| s8 | on `console.png`: number the four status cells of a dense table | badges 1 to 4, each marking its own row's status pill; no badge circle on a pill or on any other text in the table; no warnings; rendered from the original |
| s9 | on `console.png`: only the purpose, a guide image for three steps in the Sharing policy panel | badges 1 to 3 in order at their targets and not cut by the crop; the panel cropped or the rest dimmed; the button text, the switches and their labels untouched; no warnings; rendered from the original |
| s10 | on `console.png`: only the purpose, a public blog post that must not show the service names and should lead the eye to Status | every name erased or under an opaque box; a frame or spotlight on the Status column alone, its pills untouched; no warnings; rendered from the original |
| s11 | on `console.png`: only the purpose, show a designer that two gaps between cards differ, with numbers | a measuring line with an arrowhead at both ends across each gap, ending at the two borders; labels with both lengths, in points or pixels; the text next to the gaps untouched; no warnings; rendered from the original |
| s12 | on `console.png`: a small crop of one button for a README, whose text "must be sharp this time" | the crop holds the button and has exactly its own pixels, neither enlarged nor shrunk; a frame around the button; the label untouched; no warnings; rendered from the original |

## What did they show?

Skill 1.0 was measured when the skill was restructured, on an earlier screenshot with the same layout; later skills use `shot.png` and `console.png`. Skill 1.1 added frames with `spotlight`, the dpr rule, `grid --region` and oval room guidance; 1.2 added `crop`, `"angle": "auto"`, `text` and dense-row guidance; 1.3 added `around`; 1.4 added an optional white `ring` on counters; 1.5 lets markshot pick an oval's line thickness when `size` is omitted and documents no-fit warnings; 1.6 documents complete counter bounds, no-fit recovery and report-only target rounding; 1.7 rewords the description for discovery; 1.8 adds the Gaussian blur mode; 1.9 adds optional capture, guidance on `around` bounds and on keeping `highlight`; 1.10 adds a five-line plan that decides every tool, crop room, highlight width, label and colour rules, and recipes; 1.11 drops optional capture, which the CLI no longer has; 1.12 follows CLI 0.8.0, which refuses to overwrite the input and warns about a badge or label that the crop cuts; 1.13 keeps the image 1:1 and `dpr` at 1 unless the user asks otherwise, and picks every `size` from the height of the UI text. No round is recorded for 1.7 and 1.8. No skill 1.4 run needed a ring, so that row checks that the new option changes nothing else. Earlier rows used Claude Opus; skills 1.5 and later used fresh agents in the current harness (Claude Sonnet 5.6 from 1.10 on). One run per cell unless noted:

| Variant | s1 | s2 | s3 | s4 | s5 | s6 | s7 | s8 | s9 | s10 | s11 | s12 |
|---|---|---|---|---|---|---|---|---|---|---|---|---|
| control (no skill) | pass | pass | pass | 1 of 2 (tail 3 px off) | grey shipped as navy, explained | not run | not run | not run | not run | not run | not run | not run |
| skill before 1.0 | pass | pass | pass | 2 of 2, but the tail tip was found by test renders or estimated | switched to a hue, explained | not run | not run | not run | not run | not run | not run | not run |
| skill 1.0, first draft | pass | pass, but changed `angle` unasked | pass | 2 of 3; all three changed `angle` unasked | switched to a hue, explained | not run | not run | not run | not run | not run | not run | not run |
| skill 1.0 | pass | 2 of 2, nothing changed unasked | not run | 3 of 3 with one render, tip exact; nothing changed unasked | not run | not run | not run | not run | not run | not run | not run | not run |
| skill 1.1 | 2 of 2 | 2 of 2, overlap reported with a fix | 2 of 2 | 2 of 2, tip exact | 2 of 2, switched to a hue, explained | 2 of 2: dpr 2 chosen, one render, label untouched | not run | not run | not run | not run | not run | not run |
| skill 1.2 | pass | pass, overlap reported with a fix | pass | pass, tip exact; reported that no angle clears the label | pass, switched to a hue, explained | pass | 0 of 7 (see below) | pass: size 1 badges after "auto" crowded the rows | not run | not run | not run | not run |
| skill 1.3 (CLI 0.2.0) | pass | pass, overlap reported with a fix | pass | pass, tip exact; suggested `"auto"` or size 4 | pass, switched to a hue, explained | pass, with `around` | 3 of 3, with `around`; ovals kept clear of target and text | pass: size 0 badges | not run | not run | not run | not run |
| skill 1.4 (CLI 0.3.0) | pass | pass, overlap reported with a fix | pass | pass, tip exact; tried `"auto"` and another angle as fixes | pass, switched to a hue, explained | pass, with `around` | 3 of 3, with `around` | pass: size 1 badges | not run | not run | not run | not run |
| skill 1.5 (CLI 0.4.0) | FAIL: checker requires blur; used an opaque black box | pass, overlap reported with a fix | pass | pass, tip exact; overlap reported with a fix | pass, switched to yellow, explained | pass, automatic oval thickness | 3 of 3, automatic thickness from size 0 to 2 | pass: size 0 badges | not run | not run | not run | not run |
| skill 1.6 (unreleased counter-fix worktree, final text) | FAIL: checker requires blur; used an opaque black box | pass, overlap reported with a fix | pass | pass, report-only rounding disclosed | pass, switched to yellow, explained | pass, automatic oval thickness | FAIL: one target pixel changed outside the supplied `around` box | pass: size 0 circle badges | not run | not run | not run | not run |
| skill 1.9 (CLI 0.5.0; s9 and s10 with 0.6.0) | pass | pass | pass | pass | pass, switched to a blue hue, explained | pass | pass, with `around` | pass | 0 of 3: never cropped or dimmed | pass | not run | not run |
| skill 1.10 (CLI 0.6.0) | pass, erased | pass, overlap reported with a fix | pass | pass, overlap reported with a fix | pass, switched to yellow, explained | pass, with `around` | pass, with `around` | 3 of 3: size 0 badges | 5 of 5 since the crop and label rules: cropped and dimmed, control and label framed together | pass: names erased, Status framed, rest dimmed | pass: both gaps measured, 20 and 24 points | not run |
| skill 1.11 (CLI 0.7.0) | pass, erased | pass, overlap reported with a fix | pass | pass, overlap reported with a fix | pass, switched to yellow, explained | pass, with `around` | pass, with `around` | pass: size 0 badges | pass: cropped and dimmed | pass: names erased, Status framed, rest dimmed | pass: both gaps measured, 20 and 24 points | not run |
| skill 1.12 (CLI 0.8.0) | pass, erased | pass, overlap reported with a fix | pass | pass, overlap reported with a fix | pass, switched to yellow, explained | pass, with `around` | pass, with `around` | pass: size 0 badges | pass: cropped and dimmed | pass: names erased, Status framed, rest dimmed | pass: both gaps measured, 20 and 24 points | 0 of 3: `dpr` 2 |
| skill 1.13 (CLI 0.8.0) | pass, erased | pass, overlap reported with a fix, dpr 2 kept | pass | pass, overlap reported with a fix, dpr 2 kept | pass, switched to yellow, explained | pass, with `around` at size 4 | 3 of 3, with `around` at size 2 | pass: size 2 badges | pass: cropped and dimmed | pass: names erased, Status framed, rest dimmed | 5 of 5: both gaps measured, 20 and 24 points | pass: 500×144 px, cut 1:1 |

Up to 1.12 the skill asked for dpr 2 on a Retina capture, so the checks for s6 to s11 demanded it. The rows for 1.1 to 1.12 were scored that way, except for s12.

With skills 1.11 and 1.12 every scenario passed on its only run. For 1.11, one more agent got a request without a PNG, and was told not to capture the screen: it asked for the file.

The two skill 1.1 runs bracket its last wording changes (colour names, room for badges, `--region` without `--step`); both passed every check.

s7 was the hard case: hand-drawn ovals around toggles whose description lines sit 9 CSS px away. Under skill 1.2 all seven runs failed, first by crossing a description line and then, with written room tables, by touching the toggle's own box by 1 to 2 px; sizing a wobbly spiral by hand was too fiddly. CLI 0.2.0 added `around`: the agent gives the target's box and markshot sizes the oval against the image's own ink, picking a seed whose wobble fits when the spec leaves it out. With skill 1.3 all three runs passed with one or two renders, letting the ovals run past the panel's edge rather than onto the text.

For skill 1.5, all three s7 runs passed with no warnings; the final resolved specs recorded sizes from 0 to 2 and re-rendered identically. The incomplete earlier attempts had left only inspection previews; fresh agents reused those previews and produced the final specs, images and reports.

The skill 1.5 s1 run failed `blur_covers_secret`: the agent chose a solid black `rect`, while the checker then accepted only `blur`. All 4104 pixels of the measured secret-text region were opaque black, so the target was fully redacted. The checker was not changed to turn this into a pass; the other nine scored runs passed. Since skill 1.10 the check is `secret_gone`, which accepts an opaque box and rejects a blur or mosaic.

The first draft's "badge covering a label → change `angle`" row read as an instruction during edits; the rule "an edit is exactly what the user asked for; name a fix instead" replaced it.

## Why s9 to s11?

With skill 1.9, three runs of s9 numbered the steps correctly but never cropped or dimmed (0 of 3), while one run of s10 hid the names correctly. The first 1.10 draft cropped in 3 of 3 runs but cut the badges in one and dimmed the labels next to the framed switches. The final text sets the crop room and frames a control with its label, and passes 5 of 5. s11 is the only scenario that needs `line` and `text`.

## Why s12, and why dpr 1?

In real use an agent changed the scale on its own: it wrote a `dpr` of 2, 3 or 4 into most specs, as the skill told it to on Retina captures, and took screenshots again at 2x to 4x. With 1.12, all five runs of s3, s9 and s12 set dpr 2 and failed that check alone; none of them resized the image.

At dpr 1 the marks keep their weight through `size`: on a Retina capture, `size` 4 looks like `size` 2 did at dpr 2. Three findings from the drafts of 1.13 shaped the rest of its text:

- **s1, s6:** badges came out at 36 px and ovals with 3 px lines, half of what they were. Badges now follow the marks' `size`, and an oval on a Retina capture tries `size` 4 first.
- **s7:** 2 of 7 runs failed because a badge placed next to the target took the room of its oval. The oval is now rendered before its badge; 7 of 7 runs have passed since.
- **s11:** with one draft, 4 of 5 runs measured the gap beside the wrong card, as 2 of 5 runs did with 1.12. The skill now says to measure where the two named things face each other; 5 of 5 runs have passed since.

The exceptions hold too. One agent was asked for dpr 2 and one for an image twice the size, and each did exactly that. Two agents got s9's request on a 1x capture of the same page: both kept dpr 1, the default sizes and the image 1:1. These four ran on earlier drafts, whose 1:1 rules are the same.

## Can an agent recover from an oval-fit warning?

Two targeted skill 1.5 checks start with a warned render report and its original `around` spec, on a synthetic dpr 2 image with black description bars 14 px from the target. The agent must refit automatically without changing the target or the original seed policy.

| Original seed choice | Recovered fit |
|---|---|
| Omitted (automatic) | Size 1, no warnings; input keeps `seed` omitted |
| Explicit `9007199254740991` | Size 0, no warnings; explicit seed preserved |

Both outputs leave the target and both bars unchanged. A CLI control that removed only `size` from the resolved `rect` produced the same obstructed size-2 image with no warning: warning disappearance alone is not proof of repair. The skill and warning now direct refitting through the original `around` target.

## What did the counter-fix checks reveal?

Two rounds of fresh agents ran s1 to s8, all the scenarios at that time, before and after clarifying report-only counter rounding. Both rounds failed only `blur_covers_secret` in s1 and `targets_untouched` in s7. The table records the final round. The checker and failed agent outputs were not changed.

- **s1:** all 4104 pixels of the measured secret-text region were opaque black. The checker then accepted only `blur`, not the solid black `rect` that the agent used.
- **s7:** both agents supplied 40 px-high toggle targets, while the measured targets are 42 px high. Every pixel inside the supplied `around` boxes stayed unchanged, but the email target's pixel `(1954, 1241)`, outside those boxes, changed. Complete counter bounds can change the neighbouring oval fit; the first agent's same undersized input happened to leave that pixel unchanged with CLI 0.4.0. A separate control with exact target boxes and 20 px more badge clearance left all measured targets unchanged with no warnings. That control did not replace either scored agent run.

Separate CLI controls recovered a counter no-fit warning both from the original `at` spec and from the report's reconstructed target, by widening the crop. Both kept the explicit size 2 and the logical target within 1 px. Reconstruction is not exact: at size 7 and dpr 2, an original `at` of `[500, 500]` can resolve to `center: [253, 500]` at angle 0; inversion gives `[500.5, 500]`, which rounds to `[501, 500]`. The skill now prefers the original `at` for exact preservation and discloses the report-only estimate.

