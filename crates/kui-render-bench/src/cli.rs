//! The `kui-render-bench` command line. Headless only: it never opens a
//! window (first light adds one later, behind its own flag), and `--window`
//! is refused.
//!
//! Exit codes: 0 done; 1 bad arguments, a failed scene, a pending row or a
//! wake arm that could not be set up or put back; 2 no GPU adapter (0 with
//! `KUI_RENDER_NO_GPU_OK=1`); 3 a device without `TIMESTAMP_QUERY` (CPU
//! rows only); 4 the preflight refused a locked screen or a busy idle GPU;
//! 5 the bar check refused the session (an INVALID run, an `unknown` clock
//! label or a scene label that differs from the recorded row's; the reason
//! is printed). `acceptance` keeps its own codes: 0 done, 2 no adapter.
//! `ab` has the timing check's: 0 pass, 1 a regression, 2 the measurement
//! failed, 3 a person decides.
//!
//! The wake-cost study's arms ([`crate::wake`]) are flags of `run`, and
//! every run prints its `wake` row beside its line.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

use crate::gpu::OpenError;
use crate::harness::{self, Mode, OpenCx, RunSpec, TargetSpec, ThreadClass};
use crate::json::{self, Environment, Report};
use crate::measure::clock::Probe;
use crate::measure::pace::Pace;
use crate::measure::timing::Placement;
use crate::noadapter;
use crate::preflight::{self, Preflight};
use crate::report::{self, RunReport, Targets};
use crate::scenes;
use crate::wake::WakeSpec;
use crate::wake::cpu::Qos;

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
    /// The renderer's acceptance run over the grid scenes, one line per
    /// scene, phase and pacing (its own pacing and timing; `--frames=N`).
    Acceptance {
        /// Passed to the acceptance run.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The store's churn run: one grid's churn phase for minutes, sampled
    /// (`--size=1k|145k`, `--seconds=N`, `--every=N`; `--sizes=mixed` for
    /// segments of 1 to 130 quads on the 1k grid).
    Churn {
        /// Passed to the churn run.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The timing check's renderer workloads: `ab list`, `ab run` and
    /// `ab compare --base <exe> --head <exe>` (the gate script's call;
    /// docs/perf/v2-ab-check.md). Exit codes are the check's: 0 pass, 1 a
    /// regression, 2 the measurement failed, 3 a person decides.
    Ab {
        /// Passed to the timing check.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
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
enum PreflightArg {
    /// Refuse a locked screen or an idle GPU above 3 % (exit 4).
    Check,
    /// Record what the preflight sees, never refuse.
    Record,
    /// Skip it (tests that time nothing).
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ResolveArg {
    /// After the frame completed, in a submission of its own (the rule).
    AfterCompletion,
    /// In the frame's own submission: the measured stale-end failure,
    /// kept as a negative control.
    SameSubmit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ThreadClassArg {
    /// The product's frame threads' class (the default).
    UserInteractive,
    /// The class a thread the process spawns starts at.
    Default,
    Utility,
    /// No call: the process's own class, as the acceptance run has (a
    /// command-line process's main thread is user-interactive).
    Inherit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum SideClassArg {
    UserInitiated,
    Default,
    Utility,
    Background,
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
    /// Before the runs: the screen lock and the idle GPU's utilisation.
    #[arg(long, value_enum, default_value = "check")]
    preflight: PreflightArg,
    /// Also read the GPU's utilisation once a second during each run. Each
    /// reading spawns `ioreg`; frames that overlap one are left out of the
    /// timing rows and counted.
    #[arg(long)]
    gpu_util_during: bool,
    /// Where the JSON report goes.
    #[arg(long)]
    json_out: Option<PathBuf>,
    /// The run thread's scheduling class. A class the kernel does not give
    /// the thread is an arm error.
    #[arg(long, value_enum, default_value = "user-interactive")]
    thread_class: ThreadClassArg,
    /// Each frame's thread instructions and cycles, the core it starts on,
    /// and the cluster shares. The two counter reads sit between the wake
    /// and the frame's start, so compare arms with this flag on all of them.
    #[arg(long)]
    counters: bool,
    /// The time-constraint policy on the run thread (the paced period,
    /// 1 ms computation, 2 ms constraint), timeshare again after each run.
    /// The thread's class does not come back (the kernel's rule), so later
    /// runs in the same process start without one.
    #[arg(long)]
    time_constraint: bool,
    /// Spin this many µs before each paced slot instead of sleeping
    /// through it (a sleep that wakes after the slot spins nothing; the
    /// row reports the spin done). Ramp time only: NOT FOR PRODUCT USE.
    #[arg(long, value_name = "US")]
    spin_before_us: Option<u64>,
    /// An audio work interval per frame (AudioWorkIntervalCreate), under
    /// the time-constraint policy. Bench use only.
    #[arg(long)]
    work_interval: bool,
    /// The work interval's deadline after the frame's slot, in µs.
    #[arg(
        long,
        value_name = "US",
        default_value_t = 2_000,
        requires = "work_interval"
    )]
    work_interval_deadline_us: u64,
    /// One busy thread beside the run thread, at this class.
    #[arg(long, value_enum, value_name = "CLASS")]
    side_work: Option<SideClassArg>,
    /// Refused: this binary is headless only.
    #[arg(long, hide = true)]
    window: bool,
    /// Bench only, for the `quad_mix` scenes: the grid scenes draw with the
    /// quad split at this threshold (0: every slim block between full ones
    /// drawn on its own; 4294967295: none, the bucket drawn full). Unset,
    /// at `kui_render::SLIM_MIN`. Not on the product path.
    #[arg(long, hide = true, value_name = "K")]
    quad_slim_min: Option<u32>,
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
            for row in scenes::PENDING {
                println!("{:<22} pending ({}): {}", row.name, row.owner, row.about);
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
        Command::Acceptance { args } => {
            let code = crate::acceptance::main(args.into_iter());
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Command::Churn { args } => {
            let code = crate::acceptance::churn_main(args.into_iter());
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Command::Ab { args } => ExitCode::from(crate::ab::main(&crate::ab::render::TOOL, args)),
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
            quad_slim_min: args.quad_slim_min,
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
            thread: match args.thread_class {
                ThreadClassArg::UserInteractive => ThreadClass::UserInteractive,
                ThreadClassArg::Default => ThreadClass::Default,
                ThreadClassArg::Utility => ThreadClass::Utility,
                ThreadClassArg::Inherit => ThreadClass::Inherit,
            },
            gpu_util_during: args.gpu_util_during,
            wake: wake_spec(args),
        })
        .collect()
}

fn wake_spec(args: &RunArgs) -> WakeSpec {
    WakeSpec {
        counters: args.counters,
        time_constraint: args.time_constraint,
        spin_before: std::time::Duration::from_micros(args.spin_before_us.unwrap_or(0)),
        work_interval: args
            .work_interval
            .then(|| std::time::Duration::from_micros(args.work_interval_deadline_us)),
        side_work: args.side_work.map(|class| match class {
            SideClassArg::UserInitiated => Qos::UserInitiated,
            SideClassArg::Default => Qos::Default,
            SideClassArg::Utility => Qos::Utility,
            SideClassArg::Background => Qos::Background,
        }),
    }
}

fn write_report(
    args: &RunArgs,
    banner: Option<String>,
    preflight: Option<Preflight>,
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
        preflight,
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

/// The run arguments' own checks, before anything is opened.
fn check_args(args: &RunArgs) -> Result<(), String> {
    if args.window {
        return Err(WINDOW_REFUSED.to_owned());
    }
    if args.frames == 0 || !(1.0..=1_000.0).contains(&args.hz) {
        return Err("--frames must be positive and --hz within 1..=1000".to_owned());
    }
    let period_us = args.period_us.unwrap_or((1e6 / args.hz) as u64);
    if let Some(spin) = args.spin_before_us
        && (spin == 0 || spin >= period_us || args.pace != PaceArg::Paced)
    {
        return Err(format!(
            "--spin-before-us needs --pace paced and 1..{period_us} us (the period)"
        ));
    }
    if args.work_interval && !(1..=period_us).contains(&args.work_interval_deadline_us) {
        return Err(format!(
            "--work-interval-deadline-us must be 1..={period_us} us (the period)"
        ));
    }
    Ok(())
}

fn run(args: &RunArgs) -> u8 {
    if let Err(why) = check_args(args) {
        eprintln!("error: {why}");
        return 1;
    }
    let mut entries = Vec::new();
    for name in &args.scene {
        let Some(entry) = scenes::find(name) else {
            match scenes::pending(name) {
                Some(row) => eprintln!(
                    "error: {name} is a pending row: {} builds its scene",
                    row.owner
                ),
                None => {
                    eprintln!("error: unknown scene {name:?}; `kui-render-bench list` names them");
                }
            }
            return 1;
        };
        entries.push(entry);
    }
    let preflight = match args.preflight {
        PreflightArg::Off => None,
        mode => {
            let seen = preflight::check(if mode == PreflightArg::Check {
                "check"
            } else {
                "record"
            });
            eprintln!(
                "preflight: screen locked {:?}, idle GPU {:?} %",
                seen.screen_locked, seen.idle_gpu_util_pct
            );
            if let Some(why) = &seen.objection {
                if mode == PreflightArg::Check {
                    let banner = format!("PREFLIGHT REFUSED: {why}");
                    eprintln!("{banner}");
                    let _ = write_report(args, Some(banner), Some(seen), None, &[]);
                    return noadapter::EXIT_PREFLIGHT_REFUSED;
                }
                eprintln!("PREFLIGHT (recorded, not refused): {why}");
            }
            Some(seen)
        }
    };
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
                let _ = write_report(args, Some(banner), preflight, None, &[]);
                return noadapter::no_adapter_exit_code();
            }
            Err(OpenError::Other(err)) => {
                eprintln!("error: {}: {err}", entry.name);
                return 1;
            }
        };
        if args.resolve == ResolveArg::SameSubmit && scene.submits_itself() {
            eprintln!(
                "error: {}: its renderer submits itself, so a same-submit resolve has nowhere to go",
                entry.name
            );
            return 1;
        }
        let targets = Targets {
            format: scene.drawn_format().unwrap_or(targets.format),
            ..targets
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
    print_runs(args, preflight, environment, &reports, status)
}

/// Print each run's lines and the bar check, write the JSON, and give the
/// exit code: `status` (no timestamps) first, then an arm failure (1), then
/// a refused bar (5).
fn print_runs(
    args: &RunArgs,
    preflight: Option<Preflight>,
    environment: Option<Environment>,
    reports: &[RunReport],
    mut status: u8,
) -> u8 {
    for r in reports {
        println!("{}", report::line(r));
        println!("{}", report::wake_line(r));
        for error in &r.wake.arms.errors {
            eprintln!("error: {} {}: {error}", r.scene, r.wake.arm);
            status = status.max(1);
        }
    }
    let bar = crate::recorded::bar_check(reports);
    if let Some(bar) = &bar {
        println!("{}", bar.line);
        if let Some(why) = &bar.refused {
            eprintln!("BAR REFUSED: {why}");
        }
    }
    if status == noadapter::EXIT_NO_TIMESTAMPS {
        eprintln!("{}", noadapter::NO_TIMESTAMPS_LABEL);
    }
    match write_report(args, None, preflight, environment, reports) {
        0 if status != 0 => status,
        0 => bar.map_or(0, |bar| bar.exit_code()),
        failed => failed,
    }
}
