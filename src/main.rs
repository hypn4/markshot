use std::fs;
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::error::{ContextKind, ContextValue};
use clap::{CommandFactory, Parser, Subcommand};
use markshot::error::Error;
use markshot::image_io::decode_png;
use markshot::spec::Spec;
use serde::Serialize;

mod capture;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Draw the annotations of a JSON spec on a PNG and print the resolved spec.
    Render {
        /// The screenshot (PNG).
        input: PathBuf,
        /// The annotation spec (JSON), or `-` for stdin.
        #[arg(long)]
        spec: PathBuf,
        /// Where to write the annotated PNG.
        #[arg(short, long)]
        out: PathBuf,
        /// Device pixel ratio, 0.5 to 4; overrides the spec's `dpr` and the PNG's DPI.
        #[arg(long)]
        dpr: Option<f64>,
    },
    /// Overlay a labeled pixel grid on a PNG, for reading coordinates.
    Grid {
        /// The screenshot (PNG).
        input: PathBuf,
        /// Where to write the grid PNG.
        #[arg(short, long)]
        out: PathBuf,
        /// Grid spacing in pixels, at least 1; by default the smallest of 50, 100, 200, 250,
        /// 500 and 1000 that gives at most 20 intervals along the longer side.
        #[arg(long)]
        step: Option<u32>,
        /// Draw only this part of the image, `X,Y,W,H` in image pixels, with the grid of the
        /// whole image: for reading a small area at full size.
        #[arg(long, value_name = "X,Y,W,H")]
        region: Option<String>,
    },
    /// Print the JSON schema of the annotation spec.
    Schema,
    /// Capture a rectangle on one display as a PNG and print its location as JSON.
    #[command(group(clap::ArgGroup::new("mode")
        .required(true)
        .args(["region", "repeat", "interactive"])))]
    Capture {
        /// Where to write the PNG. The file must not already exist.
        #[arg(short, long)]
        out: PathBuf,
        /// Capture this rectangle in frame pixels without opening the selector.
        #[arg(long, value_name = "X,Y,W,H", value_parser = parse_capture_region)]
        region: Option<[u32; 4]>,
        /// Capture fresh pixels from the last successful area. Not supported on Linux.
        #[arg(long, conflicts_with = "display")]
        repeat: bool,
        /// Open the drag selector (human use only). May prompt for permission.
        #[arg(long)]
        interactive: bool,
        /// Select a display by number, starting at 1 for the primary display. Not supported on Linux.
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        display: Option<u32>,
        /// Let the portal ask which monitor to use for `--region` (human use only).
        #[cfg_attr(
            target_os = "linux",
            arg(long, requires = "region", conflicts_with_all = ["display", "repeat", "interactive"])
        )]
        #[cfg_attr(not(target_os = "linux"), arg(skip))]
        allow_prompt: bool,
    },
}

fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        // Every input error exits 1, usage errors included (clap's own code is 2);
        // `--help` and `--version` print to stdout and exit 0.
        Err(mut e) => {
            // Clap omits usage for missing and invalid option values. Add it for
            // capture only, leaving the existing commands' diagnostics unchanged.
            if e.use_stderr()
                && e.get(ContextKind::Usage).is_none()
                && std::env::args_os().nth(1).is_some_and(|s| s == "capture")
            {
                let mut cli = Cli::command();
                cli.build();
                if let Some(cmd) = cli.find_subcommand_mut("capture") {
                    let usage = cmd.render_usage();
                    e.insert(ContextKind::Usage, ContextValue::StyledStr(usage));
                }
            }
            // Nothing useful is left to do if printing fails.
            let _ = e.print();
            return if e.use_stderr() {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    match run(&cli.cmd) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(cmd: &Cmd) -> Result<(), Error> {
    match cmd {
        Cmd::Render {
            input,
            spec,
            out,
            dpr,
        } => render(input, spec, out, *dpr),
        Cmd::Grid {
            input,
            out,
            step,
            region,
        } => grid(input, out, *step, region.as_deref()),
        Cmd::Schema => print_json(&schemars::schema_for!(Spec)),
        Cmd::Capture {
            out,
            region,
            repeat,
            interactive,
            display,
            allow_prompt,
        } => {
            let mode = match (region, *repeat, *interactive) {
                (Some(region), false, false) => capture::Mode::Region(*region),
                (None, true, false) => capture::Mode::Repeat,
                (None, false, true) => capture::Mode::Drag,
                _ => unreachable!("clap requires exactly one capture mode"),
            };
            let req = capture::Request {
                mode,
                display: *display,
                allow_prompt: *allow_prompt,
            };
            capture::run(&req, out)
                .map_err(|reason| Error::Io(std::io::Error::other(format!("capture: {reason}"))))
        }
    }
}

/// Draws the spec on the input, writes the PNG, then prints the report.
fn render(input: &Path, spec: &Path, out: &Path, dpr: Option<f64>) -> Result<(), Error> {
    let src = decode_png(&fs::read(input).map_err(file_error(input))?)?;
    let spec = Spec::from_json(&read_spec(spec)?)?;
    let (png, report) = markshot::render::render(src, &spec, dpr)?;
    fs::write(out, png).map_err(file_error(out))?;
    print_json(&report)
}

/// Draws the grid on the input, or on the part `region` gives, and writes the PNG.
fn grid(input: &Path, out: &Path, step: Option<u32>, region: Option<&str>) -> Result<(), Error> {
    let region = region.map(parse_region).transpose()?;
    let src = decode_png(&fs::read(input).map_err(file_error(input))?)?;
    let png = markshot::grid::grid(src, step, region)?;
    fs::write(out, png).map_err(file_error(out))
}

/// `X,Y,W,H` as four whole numbers.
///
/// # Errors
/// [`Error::Spec`] at `--region` otherwise.
fn parse_region(text: &str) -> Result<[u32; 4], Error> {
    let error = || Error::Spec {
        path: "--region".to_owned(),
        message: format!("must be X,Y,W,H in whole pixels, got `{text}`"),
    };
    let values: Vec<u32> = text
        .split(',')
        .map(|v| v.trim().parse().map_err(|_| error()))
        .collect::<Result<_, _>>()?;
    <[u32; 4]>::try_from(values).map_err(|_| error())
}

/// Unlike a grid region, a capture rectangle must have exact, nonempty bounds.
fn parse_capture_region(text: &str) -> Result<[u32; 4], &'static str> {
    let [x, y, w, h] = parse_region(text).map_err(|_| "expected X,Y,W,H in whole pixels")?;
    if w == 0 || h == 0 {
        return Err("width and height must be positive");
    }
    if x.checked_add(w).is_none() || y.checked_add(h).is_none() {
        return Err("rectangle bounds overflow");
    }
    Ok([x, y, w, h])
}

/// The spec text from `path`, or from stdin when `path` is `-`.
fn read_spec(path: &Path) -> Result<String, Error> {
    if path == Path::new("-") {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        Ok(text)
    } else {
        fs::read_to_string(path).map_err(file_error(path))
    }
}

/// Turns an I/O error on `path` into one whose message starts with the path.
fn file_error(path: &Path) -> impl FnOnce(std::io::Error) -> Error {
    move |e| {
        Error::Io(std::io::Error::new(
            e.kind(),
            format!("{}: {e}", path.display()),
        ))
    }
}

/// Writes `value` to stdout as pretty JSON and a newline.
fn print_json(value: &impl Serialize) -> Result<(), Error> {
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, value).map_err(std::io::Error::from)?;
    writeln!(stdout)?;
    Ok(())
}
