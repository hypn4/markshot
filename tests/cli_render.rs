//! `markshot render`: writes the annotated PNG, prints the report as JSON, and fails with
//! exit 1 and a located message on stderr.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::cargo::cargo_bin_cmd;
use markshot::image_io::{SourceImage, decode_png, encode_png};
use serde_json::{Value, json};

/// `#FF0C01`, the default color, opaque.
const RED: [u8; 4] = [0xFF, 0x0C, 0x01, 0xFF];

/// A fresh, empty directory for one test's files.
fn work_dir(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("cli_render")
        .join(test);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes the 600×400 fixture as `input.png` in `dir`.
fn write_fixture(dir: &Path) -> PathBuf {
    let src = common::fixture(600, 400);
    let png = encode_png(src.width, src.height, &src.rgba, src.dpi, None).unwrap();
    let path = dir.join("input.png");
    fs::write(&path, png).unwrap();
    path
}

/// Runs `markshot render <input> --spec - -o <out> <extra…>` with `spec` on stdin.
fn render(input: &Path, out: &Path, spec: &Value, extra: &[&str]) -> Output {
    cargo_bin_cmd!("markshot")
        .arg("render")
        .arg(input)
        .args(["--spec", "-", "-o"])
        .arg(out)
        .args(extra)
        .write_stdin(spec.to_string())
        .output()
        .expect("markshot runs")
}

/// The report printed by a successful run.
fn report(output: &Output) -> Value {
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    serde_json::from_slice(&output.stdout).expect("stdout is JSON")
}

fn read_png(path: &Path) -> SourceImage {
    decode_png(&fs::read(path).unwrap()).unwrap()
}

/// The RGBA of pixel (`x`, `y`).
fn pixel(image: &SourceImage, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * image.width + x) * 4) as usize;
    image.rgba[i..i + 4].try_into().unwrap()
}

/// A PNG of `color` type and 8-bit depth, with `configure` adding chunks.
fn encode(
    width: u32,
    height: u32,
    color: png::ColorType,
    configure: impl FnOnce(&mut png::Info<'static>),
    data: &[u8],
) -> Vec<u8> {
    let mut info = png::Info::with_size(width, height);
    info.color_type = color;
    info.bit_depth = png::BitDepth::Eight;
    configure(&mut info);
    let mut out = Vec::new();
    let mut writer = png::Encoder::with_info(&mut out, info)
        .unwrap()
        .write_header()
        .unwrap();
    writer.write_image_data(data).unwrap();
    writer.finish().unwrap();
    out
}

#[test]
fn render_writes_png_and_report() {
    let dir = work_dir("render_writes_png_and_report");
    let input = write_fixture(&dir);
    let out = dir.join("out.png");
    let spec = json!({"annotations": [{"type": "line", "from": [40, 60], "to": [560, 340]}]});
    let report = report(&render(&input, &out, &spec, &[]));
    assert_eq!(report["width"], 600);
    assert_eq!(report["height"], 400);
    assert_eq!(report["dpr"], 2.0);
    assert_eq!(report["spec"]["dpr"], 2.0);
    assert_eq!(report["spec"]["annotations"][0]["id"], "line-1");
    assert_eq!(report["warnings"], json!([]));
    let image = read_png(&out);
    assert_eq!((image.width, image.height), (600, 400));
    assert_eq!(image.dpi, Some(144.0));
    assert_eq!(pixel(&image, 300, 200), RED, "the line's midpoint");
    assert_eq!(pixel(&image, 300, 20), [0xFF; 4], "the white band");
}

#[test]
fn rerender_from_report_is_byte_identical() {
    let dir = work_dir("rerender_from_report_is_byte_identical");
    let input = write_fixture(&dir);
    let spec = json!({
        "coords": {"space": "normalized"},
        "annotations": [
            {"type": "line", "from": [100, 150], "to": [900, 850], "end_cap": "arrow"},
            {"type": "line", "from": [100, 850], "to": [900, 150], "dash": true, "size": 4,
             "color": "#2E7CF6"}
        ]
    });
    let first_out = dir.join("first.png");
    let first = report(&render(&input, &first_out, &spec, &[]));

    let resolved = dir.join("resolved.json");
    fs::write(&resolved, first["spec"].to_string()).unwrap();
    let second_out = dir.join("second.png");
    let output = cargo_bin_cmd!("markshot")
        .arg("render")
        .arg(&input)
        .arg("--spec")
        .arg(&resolved)
        .arg("-o")
        .arg(&second_out)
        .output()
        .expect("markshot runs");
    let second = report(&output);

    assert_eq!(second["spec"], first["spec"]);
    assert!(
        fs::read(&first_out).unwrap() == fs::read(&second_out).unwrap(),
        "the PNGs differ"
    );
}

#[test]
fn bad_spec_exits_1_with_location() {
    let dir = work_dir("bad_spec_exits_1_with_location");
    let input = write_fixture(&dir);
    let out = dir.join("out.png");
    let spec =
        json!({"annotations": [{"type": "line", "from": [0, 0], "to": [10, 10], "size": 9}]});
    let output = render(&input, &out, &spec, &[]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.starts_with("error: annotations[0].size: "),
        "{stderr}"
    );
    assert!(!out.exists());
}

#[test]
fn file_errors_name_the_file() {
    let dir = work_dir("file_errors_name_the_file");
    let input = write_fixture(&dir);
    let spec = dir.join("spec.json");
    fs::write(&spec, r#"{"annotations": []}"#).unwrap();
    let out = dir.join("out.png");
    let missing = dir.join("missing.png");
    let no_dir = dir.join("no-such-dir/out.png");
    for (args, culprit) in [
        ([&missing, &spec, &out], &missing),
        ([&input, &missing, &out], &missing),
        ([&input, &spec, &no_dir], &no_dir),
    ] {
        let [input, spec, out] = args;
        let output = cargo_bin_cmd!("markshot")
            .arg("render")
            .arg(input)
            .arg("--spec")
            .arg(spec)
            .arg("-o")
            .arg(out)
            .output()
            .expect("markshot runs");
        assert_eq!(output.status.code(), Some(1), "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        let want = format!("error: {}: ", culprit.display());
        assert!(stderr.starts_with(&want), "{stderr}");
    }
}

#[test]
fn dpr_option_overrides_the_png_dpi() {
    let dir = work_dir("dpr_option_overrides_the_png_dpi");
    let input = write_fixture(&dir);
    let out = dir.join("out.png");
    let spec =
        json!({"dpr": 3, "annotations": [{"type": "line", "from": [40, 60], "to": [560, 340]}]});
    let report = report(&render(&input, &out, &spec, &["--dpr", "1"]));
    assert_eq!(report["dpr"], 1.0);
    assert_eq!(report["spec"]["dpr"], 1.0);
}

#[test]
fn missing_dpi_warns_until_dpr_is_given() {
    // Without a pHYs chunk dpr falls back to 1, which draws everything half as wide as intended
    // on a Retina capture saved without DPI, so the report asks for an explicit dpr. A `dpr`
    // in the spec (as in every resolved spec) or `--dpr` answers it.
    let dir = work_dir("missing_dpi_warns_until_dpr_is_given");
    let src = common::fixture(600, 400);
    let input = dir.join("input.png");
    fs::write(
        &input,
        encode_png(src.width, src.height, &src.rgba, None, None).unwrap(),
    )
    .unwrap();
    let out = dir.join("out.png");
    let line = json!({"type": "line", "from": [40, 60], "to": [560, 340]});
    let warned = json!([{
        "id": "image",
        "message": "the PNG has no DPI, so dpr is 1; set \"dpr\" (2 for a Retina or other \
                    HiDPI capture) to confirm it"
    }]);
    let cases: [(Value, &[&str], &Value); 3] = [
        (json!({"annotations": [line]}), &[], &warned),
        (json!({"dpr": 1, "annotations": [line]}), &[], &json!([])),
        (json!({"annotations": [line]}), &["--dpr", "2"], &json!([])),
    ];
    for (spec, extra, want) in cases {
        let report = report(&render(&input, &out, &spec, extra));
        assert_eq!(&report["warnings"], want, "{spec} {extra:?}");
    }
}

#[test]
fn grayscale_and_palette_inputs_render() {
    let dir = work_dir("grayscale_and_palette_inputs_render");
    let spec = json!({"annotations": [{"type": "line", "from": [5, 20], "to": [55, 20]}]});
    let icc = b"not really a profile".to_vec();

    // Mid-gray, 144 dpi (dpr 2: a 6 px line over rows 17–22), with an ICC profile.
    let gray = dir.join("gray.png");
    let gray_icc = icc.clone();
    let configure = move |info: &mut png::Info<'static>| {
        info.pixel_dims = Some(png::PixelDimensions {
            xppu: 5669,
            yppu: 5669,
            unit: png::Unit::Meter,
        });
        info.icc_profile = Some(gray_icc.into());
    };
    let data = [0x80; 60 * 40];
    fs::write(
        &gray,
        encode(60, 40, png::ColorType::Grayscale, configure, &data),
    )
    .unwrap();
    let out = dir.join("gray-out.png");
    assert_eq!(report(&render(&gray, &out, &spec, &[]))["dpr"], 2.0);
    let image = read_png(&out);
    assert_eq!((image.width, image.height), (60, 40));
    assert_eq!(image.dpi, Some(144.0));
    assert_eq!(image.icc, Some(icc));
    assert_eq!(pixel(&image, 30, 5), [0x80, 0x80, 0x80, 0xFF]);
    assert_eq!(pixel(&image, 30, 20), RED);

    // Index 0 transparent (left half), index 1 opaque green (right half), no pHYs (dpr 1: a
    // 3 px line over rows 18–20).
    let palette = dir.join("palette.png");
    let configure = |info: &mut png::Info<'static>| {
        info.palette = Some(vec![0, 0, 0xFF, 0, 0xFF, 0].into());
        info.trns = Some(vec![0].into());
    };
    let data: Vec<u8> = (0..40)
        .flat_map(|_| (0..60).map(|x| u8::from(x >= 30)))
        .collect();
    fs::write(
        &palette,
        encode(60, 40, png::ColorType::Indexed, configure, &data),
    )
    .unwrap();
    let out = dir.join("palette-out.png");
    assert_eq!(report(&render(&palette, &out, &spec, &[]))["dpr"], 1.0);
    let image = read_png(&out);
    assert_eq!(pixel(&image, 10, 5)[3], 0, "transparent stays transparent");
    assert_eq!(pixel(&image, 50, 5), [0, 0xFF, 0, 0xFF]);
    assert_eq!(pixel(&image, 10, 20), RED, "over transparent");
    assert_eq!(pixel(&image, 50, 20), RED, "over green");
}

#[test]
fn zero_length_line_warns_and_succeeds() {
    let dir = work_dir("zero_length_line_warns_and_succeeds");
    let input = write_fixture(&dir);
    let out = dir.join("out.png");
    let spec = json!({"annotations": [{"type": "line", "from": [100, 100], "to": [100, 100]}]});
    let output = render(&input, &out, &spec, &[]);
    let report = report(&output);
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["id"], "line-1");
    assert_eq!(report["spec"]["annotations"], json!([]));
    assert!(output.stderr.is_empty(), "warnings go only in the report");
    assert!(
        read_png(&out).rgba == common::fixture(600, 400).rgba,
        "nothing is drawn"
    );
}

#[test]
fn line_off_image_is_clipped() {
    let dir = work_dir("line_off_image_is_clipped");
    let input = write_fixture(&dir);
    let out = dir.join("out.png");
    let spec = json!({"annotations": [{"type": "line", "from": [300, 200], "to": [5000, 5000]}]});
    let report = report(&render(&input, &out, &spec, &[]));
    let warnings = report["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["id"], "line-1");
    let image = read_png(&out);
    assert_eq!((image.width, image.height), (600, 400));
    assert_eq!(pixel(&image, 350, 251), RED);
    // The line leaves the image through the bottom edge near x = 495.
    assert_eq!(pixel(&image, 495, 399), RED);
}

#[test]
fn switching_fill_in_the_report_takes_the_new_fills_opacity() {
    // An agent frames something with an outline, then switches the stdout spec's `fill` to
    // `solid` to redact it: the box must come out opaque, not at an alpha left over from the
    // outline.
    let dir = work_dir("switching_fill_in_the_report_takes_the_new_fills_opacity");
    let input = write_fixture(&dir);
    let out = dir.join("out.png");
    let spec = json!({"annotations": [
        {"type": "rect", "fill": "outline", "color": "#000000", "rect": [100, 20, 200, 80]}
    ]});
    let mut resolved = report(&render(&input, &out, &spec, &[]))["spec"].clone();
    let rect = &mut resolved["annotations"][0];
    assert_eq!(
        rect.get("fill_alpha"),
        None,
        "a default fill_alpha is left out"
    );
    rect["fill"] = json!("solid");
    report(&render(&input, &out, &resolved, &[]));
    assert_eq!(pixel(&read_png(&out), 200, 60), [0, 0, 0, 0xFF]);
}

/// A minimal ICC profile whose `desc` tag (ICC v2 `textDescriptionType`) reads `description`.
fn icc_profile(description: &str) -> Vec<u8> {
    let mut tag = b"desc\0\0\0\0".to_vec();
    tag.extend(u32::try_from(description.len() + 1).unwrap().to_be_bytes());
    tag.extend(description.as_bytes());
    tag.push(0);
    tag.extend([0u8; 79]); // empty Unicode and ScriptCode descriptions
    let mut icc = vec![0u8; 128];
    icc.extend(1u32.to_be_bytes());
    icc.extend(b"desc");
    icc.extend(144u32.to_be_bytes());
    icc.extend(u32::try_from(tag.len()).unwrap().to_be_bytes());
    icc.extend(tag);
    let size = u32::try_from(icc.len()).unwrap();
    icc[..4].copy_from_slice(&size.to_be_bytes());
    icc
}

#[test]
fn other_colour_profiles_warn() {
    // A profile other than sRGB or Display P3 (here a display's own, as macOS tags some
    // captures) is treated as sRGB, with a warning (docs/design.md, "Colour handling"); the
    // profile is kept.
    let dir = work_dir("other_colour_profiles_warn");
    let src = common::fixture(600, 400);
    let spec = json!({"annotations": [{"type": "line", "from": [40, 60], "to": [560, 340]}]});
    for (description, warned) in [
        ("Color LCD", true),
        ("sRGB IEC61966-2.1", false),
        ("Display P3", false),
    ] {
        let icc = icc_profile(description);
        let input = dir.join("input.png");
        let png = encode_png(src.width, src.height, &src.rgba, src.dpi, Some(&icc)).unwrap();
        fs::write(&input, png).unwrap();
        let out = dir.join("out.png");
        let report = report(&render(&input, &out, &spec, &[]));
        let want = if warned {
            json!([{
                "id": "image",
                "message": "the image's colour profile is not sRGB or Display P3; treated as sRGB"
            }])
        } else {
            json!([])
        };
        assert_eq!(report["warnings"], want, "{description}");
        assert_eq!(read_png(&out).icc, Some(icc), "{description}");
    }
}

#[test]
fn the_output_cannot_overwrite_the_input() {
    // Every later render starts from the original, so `-o` naming it is refused, however the
    // path is spelled, and the file keeps its bytes.
    let dir = work_dir("the_output_cannot_overwrite_the_input");
    let input = write_fixture(&dir);
    let before = fs::read(&input).unwrap();
    let name = input.file_name().unwrap();
    let detour = dir.join("..").join(dir.file_name().unwrap()).join(name);
    let spec = json!({"annotations": [{"type": "rect", "rect": [100, 100, 200, 80]}]});
    for out in [&input, &detour] {
        let grid = cargo_bin_cmd!("markshot")
            .arg("grid")
            .args([&input, Path::new("-o"), out])
            .output()
            .expect("markshot runs");
        for output in [render(&input, out, &spec, &[]), grid] {
            assert_eq!(
                output.status.code(),
                Some(1),
                "{}: {output:?}",
                out.display()
            );
            assert!(output.stdout.is_empty(), "{output:?}");
            assert_eq!(
                String::from_utf8_lossy(&output.stderr),
                "error: --out: must not name the input image, which would be overwritten\n"
            );
            assert!(fs::read(&input).unwrap() == before, "the input changed");
        }
    }
}

#[test]
fn crop_writes_only_that_part_and_round_trips() {
    // `"crop": [100, 50, 200, 120]` on the 600×400 fixture writes a 200×120 PNG whose pixels
    // are the full render's from (100, 50), with the DPI kept; the report still describes the
    // whole image, and its resolved spec (with the crop) renders the same bytes again.
    let dir = work_dir("crop_writes_only_that_part_and_round_trips");
    let input = write_fixture(&dir);
    let line = json!({"type": "line", "from": [40, 60], "to": [560, 340]});
    let full = dir.join("full.png");
    report(&render(&input, &full, &json!({"annotations": [line]}), &[]));
    let out = dir.join("out.png");
    let spec = json!({"crop": [100, 50, 200, 120], "annotations": [line]});
    let first = report(&render(&input, &out, &spec, &[]));
    assert_eq!(
        (first["width"].clone(), first["height"].clone()),
        (json!(600), json!(400))
    );
    assert_eq!(first["spec"]["crop"], json!([100.0, 50.0, 200.0, 120.0]));
    let (full, cropped) = (read_png(&full), read_png(&out));
    assert_eq!((cropped.width, cropped.height), (200, 120));
    assert_eq!(cropped.dpi, Some(144.0));
    for (x, y) in [(0, 0), (199, 119), (150, 70), (60, 30)] {
        assert_eq!(
            pixel(&cropped, x, y),
            pixel(&full, x + 100, y + 50),
            "({x}, {y})"
        );
    }
    let again = dir.join("again.png");
    report(&render(&input, &again, &first["spec"], &[]));
    assert!(
        fs::read(&again).unwrap() == fs::read(&out).unwrap(),
        "the PNGs differ"
    );
}

#[test]
fn auto_angle_avoids_busy_pixels_and_round_trips() {
    // On a white image with a black-and-white checkerboard where the default 135° would put
    // the badge (up-right of `at`), "auto" picks another side; the report gives the number it
    // picked, and feeding the report's spec back draws the same bytes.
    let dir = work_dir("auto_angle_avoids_busy_pixels_and_round_trips");
    let (w, h) = (400_u32, 300_u32);
    let rgba: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let busy = x > 200 && y < 150 && (x / 4 + y / 4) % 2 == 0;
            let v = if busy { 0 } else { 255 };
            [v, v, v, 255]
        })
        .collect();
    let input = dir.join("input.png");
    fs::write(&input, encode_png(w, h, &rgba, Some(144.0), None).unwrap()).unwrap();
    let out = dir.join("out.png");
    let spec = json!({"annotations": [{"type": "counter", "at": [200, 150], "angle": "auto"}]});
    let first = report(&render(&input, &out, &spec, &[]));
    let angle = first["spec"]["annotations"][0]["angle"].as_f64().unwrap();
    assert!(!(90.0..=180.0).contains(&angle), "{angle}");
    let again = dir.join("again.png");
    report(&render(&input, &again, &first["spec"], &[]));
    assert!(
        fs::read(&again).unwrap() == fs::read(&out).unwrap(),
        "the PNGs differ"
    );
}

/// The 240×42 target box `(x0, y0, x1, y1)` at (300, 180) of an 800×400 white dpr 2 image,
/// and the two black "description" bars `gap` px above and below it, 400×12 px each, as
/// under a toggle in a dense settings list. Writes the image as `input.png` in `dir`.
type Boxes = ((u32, u32, u32, u32), [(u32, u32, u32, u32); 2]);
fn dense_rows(dir: &Path, gap: u32) -> (PathBuf, Boxes) {
    let (w, h) = (800_u32, 400_u32);
    let target = (300_u32, 180_u32, 540_u32, 222_u32);
    let bars = [
        (300, 180 - gap - 12, 700, 180 - gap),
        (300, 222 + gap, 700, 222 + gap + 12),
    ];
    let inside = |x: u32, y: u32, (x0, y0, x1, y1): (u32, u32, u32, u32)| {
        (x0..x1).contains(&x) && (y0..y1).contains(&y)
    };
    let rgba: Vec<u8> = (0..h)
        .flat_map(|y| (0..w).map(move |x| (x, y)))
        .flat_map(|(x, y)| {
            let v = if bars.iter().any(|&b| inside(x, y, b)) {
                0
            } else {
                255
            };
            [v, v, v, 255]
        })
        .collect();
    let input = dir.join("input.png");
    fs::write(&input, encode_png(w, h, &rgba, Some(144.0), None).unwrap()).unwrap();
    (input, (target, bars))
}

/// Asserts that `out` matches `src` everywhere inside `boxes`.
fn untouched(out: &SourceImage, src: &SourceImage, boxes: &[(u32, u32, u32, u32)], what: &str) {
    for &(x0, y0, x1, y1) in boxes {
        for y in y0..y1 {
            for x in x0..x1 {
                assert_eq!(pixel(out, x, y), pixel(src, x, y), "{what}: ({x}, {y})");
            }
        }
    }
}

#[test]
fn oval_around_clears_its_target_and_the_text_next_to_it() {
    // Bars 18 px from the target. For every id tried, a hand-drawn oval drawn `around` the
    // target leaves the target untouched, and with the thinner size 1 line also both bars.
    let dir = work_dir("oval_around_clears_its_target_and_the_text_next_to_it");
    let (input, (target, bars)) = dense_rows(&dir, 18);
    let src = read_png(&input);
    let out = dir.join("out.png");
    // Without a seed the fit may also pick one of the next seeds, here from each id's own.
    let ids = ["a", "b", "c", "d", "e", "f"];
    for (size, kept) in [(1, vec![target, bars[0], bars[1]]), (2, vec![target])] {
        for id in ids {
            let spec = json!({"annotations": [{"type": "oval", "id": id, "size": size,
                "around": [300, 180, 240, 42]}]});
            report(&render(&input, &out, &spec, &[]));
            untouched(
                &read_png(&out),
                &src,
                &kept,
                &format!("size {size}, id {id}"),
            );
        }
    }
}

#[test]
fn oval_around_without_a_size_takes_the_thickest_line_that_fits() {
    // Bars 14 px from the target leave no room for the default size 2 line. Left out, `size`
    // drops to the thickest that keeps clear of target and bars, which the report gives, with
    // no warning; given as 2, the oval stays at 2 and the report warns.
    let dir = work_dir("oval_around_without_a_size_takes_the_thickest_line_that_fits");
    let (input, (target, bars)) = dense_rows(&dir, 14);
    let src = read_png(&input);
    let out = dir.join("out.png");
    let spec = json!({"annotations": [{"type": "oval", "id": "a",
        "around": [300, 180, 240, 42]}]});
    let first = report(&render(&input, &out, &spec, &[]));
    // Size 1 clears these bars; selecting size 0 would be unnecessarily thin.
    assert_eq!(first["spec"]["annotations"][0]["size"], json!(1));
    assert_eq!(first["warnings"], json!([]));
    untouched(
        &read_png(&out),
        &src,
        &[target, bars[0], bars[1]],
        "automatically fitted oval",
    );
    let spec = json!({"annotations": [{"type": "oval", "id": "a", "size": 2,
        "around": [300, 180, 240, 42]}]});
    let given = report(&render(&input, &out, &spec, &[]));
    assert_eq!(given["spec"]["annotations"][0]["size"], json!(2));
    let warnings = given["warnings"].as_array().unwrap();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0]["id"], json!("a"));
}

#[test]
fn a_ringed_counter_has_a_white_ring_outside_its_body() {
    // Size 2 at dpr 1: a 36 px badge, radius 18, and a ring 36/12 = 3 px wide outside it, so
    // from 18 to 21 px off the center. On mid grey, a ringed circle at (80, 100) turns the
    // pixel centred 19.5 px above it white and leaves the one 22.5 px above alone; a plain one
    // at (200, 100) leaves 19.5 px grey. A bubble's tail pointing right toward `at` x = 150
    // ends near x = 147, so the pixel at x = 148 stays grey past a plain bubble's tip and turns
    // white within a ringed one's ring: the ring follows the tail. The report's spec keeps
    // `ring` and re-renders the same bytes.
    let dir = work_dir("a_ringed_counter_has_a_white_ring_outside_its_body");
    let (w, h) = (300_u32, 200_u32);
    let rgba: Vec<u8> = (0..w * h).flat_map(|_| [128, 128, 128, 255]).collect();
    let input = dir.join("input.png");
    fs::write(&input, encode_png(w, h, &rgba, Some(72.0), None).unwrap()).unwrap();
    let out = dir.join("out.png");
    let spec = json!({"annotations": [
        {"type": "counter", "center": [80, 100], "style": "circle", "ring": true},
        {"type": "counter", "center": [200, 100], "style": "circle"},
        {"type": "counter", "at": [150, 170], "angle": 0, "ring": true},
        {"type": "counter", "at": [150, 40], "angle": 0}
    ]});
    let first = report(&render(&input, &out, &spec, &[]));
    let image = read_png(&out);
    let (white, grey) = ([255, 255, 255, 255], [128, 128, 128, 255]);
    assert_eq!(pixel(&image, 80, 80), white);
    assert_eq!(pixel(&image, 80, 77), grey);
    assert_eq!(pixel(&image, 200, 80), grey);
    assert_eq!(pixel(&image, 148, 170), white);
    assert_eq!(pixel(&image, 148, 40), grey);
    let annotations = &first["spec"]["annotations"];
    assert_eq!(annotations[0]["ring"], json!(true));
    assert_eq!(annotations[1].get("ring"), None);
    let again = dir.join("again.png");
    report(&render(&input, &again, &first["spec"], &[]));
    assert!(
        fs::read(&again).unwrap() == fs::read(&out).unwrap(),
        "the PNGs differ"
    );
}

#[test]
fn counter_tail_clipping_warns_even_when_the_circle_fits() {
    let dir = work_dir("counter_tail_clipping_warns_even_when_the_circle_fits");
    let input = write_fixture(&dir);
    let spec = json!({"dpr": 1, "annotations": [
        {"type": "counter", "id": "bubble", "center": [580, 120], "angle": 0},
        {"type": "counter", "id": "pin", "center": [200, 380], "angle": 90,
         "style": "pin"},
        {"type": "counter", "id": "ring", "center": [578, 250], "angle": 0,
         "ring": true}
    ]});
    let result = report(&render(&input, &dir.join("out.png"), &spec, &[]));
    let warnings = result["warnings"].as_array().unwrap();
    let ids: Vec<_> = warnings.iter().map(|w| w["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["bubble", "pin", "ring"]);
    assert!(
        warnings
            .iter()
            .all(|w| w["message"].as_str().unwrap().contains("clipped"))
    );
}

#[test]
fn counter_visible_tail_and_tail_ring_are_not_skipped() {
    let dir = work_dir("counter_visible_tail_and_tail_ring_are_not_skipped");
    let input = write_fixture(&dir);
    // R = 18: the bubble reaches 27 px right of its center. The first tail reaches x = 7;
    // the second stops at x = -1, but its 3 px outer ring reaches the image.
    let spec = json!({"dpr": 1, "annotations": [
        {"type": "counter", "id": "tail", "center": [-20, 200], "angle": 0},
        {"type": "counter", "id": "ring", "center": [-28, 300], "angle": 0,
         "ring": true}
    ]});
    let out = dir.join("out.png");
    let result = report(&render(&input, &out, &spec, &[]));
    let annotations = result["spec"]["annotations"].as_array().unwrap();
    let ids: Vec<_> = annotations
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["tail", "ring"]);
    let image = read_png(&out);
    assert_eq!(pixel(&image, 2, 200), RED);
    assert_eq!(pixel(&image, 0, 300), [255; 4]);
}

#[test]
fn counter_long_numbers_keep_all_digits_inside_the_body() {
    let dir = work_dir("counter_long_numbers_keep_all_digits_inside_the_body");
    let input = dir.join("input.png");
    let rgba: Vec<u8> = (0..400 * 300).flat_map(|_| [128, 128, 128, 255]).collect();
    fs::write(&input, encode_png(400, 300, &rgba, None, None).unwrap()).unwrap();
    // Radius comes from the documented diameter: size 2 is 36 pt, size 7 is 150 pt.
    for (size, dpr, number, radius, min_aspect, max_aspect) in [
        (2, 2, 1000_u32, 36.0_f64, 2.9, 3.5),
        (2, 2, u32::MAX, 36.0, 7.5, 10.0),
        (7, 1, 1000, 75.0, 2.9, 3.5),
        (7, 1, u32::MAX, 75.0, 7.5, 10.0),
    ] {
        for (color, white) in [("#FF0C01", true), ("#FFDC2C", false)] {
            let spec = json!({"dpr": dpr, "annotations": [
                {"type": "counter", "center": [200, 150], "style": "circle",
                 "size": size, "number": number, "color": color}
            ]});
            let out = dir.join("out.png");
            let first = report(&render(&input, &out, &spec, &[]));
            let image = read_png(&out);
            let mask: Vec<bool> = image
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| {
                    if white {
                        p[..3].iter().all(|&v| v > 210)
                    } else {
                        p[..3].iter().all(|&v| v < 64)
                    }
                })
                .collect();
            let mut ink_bounds: Option<[u32; 4]> = None;
            for y in 0..300_u32 {
                for x in 0..400_u32 {
                    if mask[(y * 400 + x) as usize] {
                        let dx = f64::from(x) + 0.5 - 200.0;
                        let dy = f64::from(y) + 0.5 - 150.0;
                        assert!(
                            dx * dx + dy * dy <= (radius - 1.0).powi(2),
                            "{number}, size {size}, dpr {dpr}, {color}: ink outside at ({x}, {y})"
                        );
                        if let Some([left, top, right, bottom]) = &mut ink_bounds {
                            *left = (*left).min(x);
                            *top = (*top).min(y);
                            *right = (*right).max(x);
                            *bottom = (*bottom).max(y);
                        } else {
                            ink_bounds = Some([x, y, x, y]);
                        }
                    }
                }
            }
            // Unclipped "1000" is about 3.2 times as wide as tall; "4294967295" about 8.6.
            // Allow pixel rounding at small sizes, but reject clipping or dropping most digits
            // instead of uniformly shrinking the complete line.
            let [left, top, right, bottom] = ink_bounds.expect("visible numeric ink");
            let aspect = f64::from(right - left + 1) / f64::from(bottom - top + 1);
            assert!(
                (min_aspect..=max_aspect).contains(&aspect),
                "{number}, size {size}, dpr {dpr}, {color}: numeric aspect ratio {aspect}"
            );
            let again = dir.join("again.png");
            report(&render(&input, &again, &first["spec"], &[]));
            assert_eq!(fs::read(&out).unwrap(), fs::read(&again).unwrap());
        }
    }
}

#[test]
fn counter_auto_angle_does_not_treat_texture_as_no_room() {
    let dir = work_dir("counter_auto_angle_does_not_treat_texture_as_no_room");
    let rgba: Vec<u8> = (0..300_u32)
        .flat_map(|y| {
            (0..400_u32).flat_map(move |x| {
                let v = if (x / 4 + y / 4) % 2 == 0 { 80 } else { 180 };
                [v, v, v, 255]
            })
        })
        .collect();
    let input = dir.join("input.png");
    fs::write(&input, encode_png(400, 300, &rgba, None, None).unwrap()).unwrap();
    let spec = json!({"dpr": 1, "annotations": [
        {"type": "counter", "at": [200, 150], "angle": "auto"}
    ]});
    let result = report(&render(&input, &dir.join("out.png"), &spec, &[]));
    assert_eq!(result["warnings"], json!([]));
}

#[test]
fn a_label_plate_has_circular_corners_a_quarter_em_wide() {
    // Size 7 at dpr 4 sets 40 pt text, a 160 px em, so the plate's corners are circles of
    // radius 40 px centred 40 px in from each side. A black plate at (20, 20) on white leaves
    // the pixel 8 px in from its top-left corner (centre 8.5 px in, 44.5 px from the corner
    // circle's centre) white, and fills the one 20 px in (27.6 px from it).
    let dir = work_dir("a_label_plate_has_circular_corners_a_quarter_em_wide");
    let (w, h) = (900_u32, 400_u32);
    let rgba: Vec<u8> = (0..w * h).flat_map(|_| [255, 255, 255, 255]).collect();
    let input = dir.join("input.png");
    fs::write(&input, encode_png(w, h, &rgba, Some(72.0), None).unwrap()).unwrap();
    let out = dir.join("out.png");
    let spec = json!({"dpr": 4, "annotations": [
        {"type": "text", "at": [20, 20], "text": "Hi", "size": 7, "color": "#000000"}
    ]});
    report(&render(&input, &out, &spec, &[]));
    let image = read_png(&out);
    assert_eq!(pixel(&image, 28, 28), [255, 255, 255, 255]);
    assert_eq!(pixel(&image, 40, 40), [0, 0, 0, 255]);
}
