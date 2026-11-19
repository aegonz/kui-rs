//! The `kui-render-bench` command line. Headless only: it never opens a
//! window (first light adds one later, behind its own flag), and `--window`
//! is refused.
//!
//! Exit codes: 0 done; 1 bad arguments or a failed scene; 2 no GPU adapter
//! (0 with `KUI_RENDER_NO_GPU_OK=1`); 3 a device without `TIMESTAMP_QUERY`
//! (CPU rows only).

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

use crate::gpu::OpenError;
use crate::harness::{self, Mode, OpenCx, RunSpec, TargetSpec};
use crate::json::{self, Environment, Report};
use crate::measure::clock::Probe;
use crate::measure::pace::Pace;
use crate::measure::timing::Placement;
use crate::noadapter;
use crate::report::{self, RunReport, Targets};
use crate::scenes;

#[derive(Parser, Debug)]
#[command(
    name = "kui-render-bench",
    about = "Headless GPU and CPU timing of KUI's renderer scenes (no window)."
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// List the registered scenes.
    List,
    /// Run scenes offscreen, paced and back to back.
    Run(RunArgs),
    /// GPU rows of reports.
    Gpu(GpuArgs),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum PaceArg {
    /// Paced, then back to back (the clock label needs both).
    Both,
    Paced,
    BackToBack,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ModeArg {
    /// Each frame waits for its GPU work (the prototype's mode; parity).
    Wait,
    /// Frames are not waited for (the product's mode).
    Free,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum FormatArg {
    /// `Bgra8UnormSrgb`: the product's retained target and drawable.
    Srgb,
    /// `Bgra8Unorm`: the prototype's format, for comparison.
    Unorm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ResolveArg {
    /// After the frame completed, in a submission of its own (the rule).
    AfterCompletion,
    /// In the frame's own submission: the measured stale-end failure,
    /// kept as a negative control.
    SameSubmit,
}

#[derive(clap::Args, Debug)]
struct GpuArgs {
    /// Compare two reports' GPU rows, run by run (advisory; nothing is
    /// gated).
    #[arg(long, num_args = 2, value_names = ["BASE", "HEAD"], required = true)]
    compare: Vec<PathBuf>,
}

#[derive(clap::Args, Debug)]
#[allow(clippy::struct_excessive_bools)]
struct RunArgs {
    /// Scenes to run, comma separated (see `list`).
    #[arg(long, value_delimiter = ',', required = true)]
    scene: Vec<String>,
    #[arg(long, value_enum, default_value = "both")]
    pace: PaceArg,
    /// The display's refresh rate for paced runs.
    #[arg(long, default_value_t = 120.0)]
    hz: f64,
    /// The display's period in microseconds (overrides --hz).
    #[arg(long)]
    period_us: Option<u64>,
    /// Measured frames per run.
    #[arg(long, default_value_t = 600)]
    frames: usize,
    /// Frames run before measuring.
    #[arg(long, default_value_t = 30)]
    warmup: usize,
    #[arg(long, value_enum, default_value = "wait")]
    mode: ModeArg,
    #[arg(long, value_enum, default_value = "srgb")]
    format: FormatArg,
    /// The retained target's size.
    #[arg(long, default_value = "3024x1964", value_parser = parse_size)]
    retained: (u32, u32),
    /// The drawable-sized target's size (default: the retained size).
    #[arg(long, value_parser = parse_size)]
    drawable: Option<(u32, u32)>,
    #[arg(long, value_enum, default_value = "after-completion")]
    resolve: ResolveArg,
    /// Skip the clock probe (then every clock label is inconclusive).
    #[arg(long)]
    no_probe: bool,
    /// Where the JSON report goes.
    #[arg(long)]
    json_out: Option<PathBuf>,
    /// Refused: this binary is headless only.
    #[arg(long, hide = true)]
    window: bool,
}

fn parse_size(text: &str) -> Result<(u32, u32), String> {
    let (w, h) = text
        .split_once('x')
        .ok_or_else(|| format!("want WIDTHxHEIGHT, got {text:?}"))?;
    let parse = |s: &str| s.parse::<u32>().map_err(|_| format!("bad size {text:?}"));
    let (w, h) = (parse(w)?, parse(h)?);
    if w == 0 || h == 0 || w > 16_384 || h > 16_384 {
        return Err(format!("size {text:?} out of range 1..=16384"));
    }
    Ok((w, h))
}

/// The refusal printed for `--window`.
pub const WINDOW_REFUSED: &str = "kui-render-bench is headless only and never opens a window \
                                  (first light adds one later, behind its own flag)";

/// The binary's entry point.
pub fn main() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let code = u8::from(err.use_stderr());
            let _ = err.print();
            return ExitCode::from(code);
        }
    };
    match cli.command {
        Command::List => {
            for entry in scenes::all() {
                println!("{:<22} {}", entry.name, entry.about);
            }
            ExitCode::SUCCESS
        }
        Command::Gpu(GpuArgs { compare }) => match json::compare(&compare[0], &compare[1]) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("error: {err}");
                ExitCode::from(1)
            }
        },
        Command::Run(args) => ExitCode::from(run(&args)),
    }
}

/// The targets every scene of this invocation is opened with.
fn targets(args: &RunArgs) -> (OpenCx, Targets) {
    let format = match args.format {
        FormatArg::Srgb => wgpu::TextureFormat::Bgra8UnormSrgb,
        FormatArg::Unorm => wgpu::TextureFormat::Bgra8Unorm,
    };
    let drawable = args.drawable.unwrap_or(args.retained);
    let spec = |(width, height): (u32, u32)| TargetSpec {
        width,
        height,
        format,
    };
    (
        OpenCx {
            retained: spec(args.retained),
            drawable: spec(drawable),
        },
        Targets {
            format,
            retained: args.retained.into(),
            drawable: drawable.into(),
        },
    )
}

/// The runs each scene gets, in order.
fn run_specs(args: &RunArgs) -> Vec<RunSpec> {
    let paced_at = args.period_us.map_or_else(
        || Pace::hz(args.hz),
        |us| Pace::Paced {
            period: std::time::Duration::from_micros(us.max(1)),
        },
    );
    let paces = match args.pace {
        PaceArg::Both => vec![paced_at, Pace::BackToBack],
        PaceArg::Paced => vec![paced_at],
        PaceArg::BackToBack => vec![Pace::BackToBack],
    };
    paces
        .into_iter()
        .map(|pace| RunSpec {
            pace,
            mode: match args.mode {
                ModeArg::Wait => Mode::Wait,
                ModeArg::Free => Mode::Free,
            },
            frames: args.frames,
            warmup: args.warmup,
            placement: match args.resolve {
                ResolveArg::AfterCompletion => Placement::AfterCompletion,
                ResolveArg::SameSubmit => Placement::SameSubmit,
            },
        })
        .collect()
}

fn write_report(
    args: &RunArgs,
    banner: Option<String>,
    environment: Option<Environment>,
    runs: &[RunReport],
) -> u8 {
    let Some(path) = &args.json_out else {
        return 0;
    };
    let report = Report {
        tool: "kui-render-bench",
        command: std::env::args().collect(),
        banner,
        environment,
        runs,
    };
    match json::write(path, &report) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: {err}");
            1
        }
    }
}

fn run(args: &RunArgs) -> u8 {
    if args.window {
        eprintln!("error: {WINDOW_REFUSED}");
        return 1;
    }
    if args.frames == 0 || !(1.0..=1_000.0).contains(&args.hz) {
        eprintln!("error: --frames must be positive and --hz within 1..=1000");
        return 1;
    }
    let mut entries = Vec::new();
    for name in &args.scene {
        let Some(entry) = scenes::find(name) else {
            eprintln!("error: unknown scene {name:?}; `kui-render-bench list` names them");
            return 1;
        };
        entries.push(entry);
    }
    let (cx, targets) = targets(args);
    let specs = run_specs(args);
    let mut reports: Vec<RunReport> = Vec::new();
    let mut environment = None;
    let mut status = 0;
    for entry in entries {
        let mut scene = match (entry.open)(&cx) {
            Ok(scene) => scene,
            Err(OpenError::NoAdapter(reason)) => {
                let banner = noadapter::banner(&reason);
                eprintln!("{banner}");
                let _ = write_report(args, Some(banner), None, &[]);
                return noadapter::no_adapter_exit_code();
            }
            Err(OpenError::Other(err)) => {
                eprintln!("error: {}: {err}", entry.name);
                return 1;
            }
        };
        let (device, queue) = (scene.device().clone(), scene.queue().clone());
        if environment.is_none() {
            environment = Some(Environment::of(&device, &queue, &device.adapter_info()));
        }
        let mut probe = if args.no_probe {
            None
        } else {
            Probe::new(&device, &queue).ok()
        };
        for spec in &specs {
            let result = harness::run(scene.as_mut(), spec, probe.as_mut());
            if !result.timestamps() {
                status = noadapter::EXIT_NO_TIMESTAMPS;
            }
            reports.push(report::summarize(entry.name, &result, targets));
        }
    }
    report::label_clocks(&mut reports);
    for r in &reports {
        println!("{}", report::line(r));
    }
    if status == noadapter::EXIT_NO_TIMESTAMPS {
        eprintln!("{}", noadapter::NO_TIMESTAMPS_LABEL);
    }
    match write_report(args, None, environment, &reports) {
        0 => status,
        failed => failed,
    }
}
