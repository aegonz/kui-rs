//! `kui-canary`: run the replica and canary scenes and check their reports.
//!
//! T1 runs the built frame-loop scenes offscreen; `t1-cold` runs RS-05's
//! transitions in fresh processes (hidden `t1-cold-child` children); T3
//! opens real windows (owner-run). Scenes, scripts and tiers not built yet
//! refuse with one message.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, Subcommand};
use kui_canary::report::{
    CanaryRunReport, ColdTierReport, ProfileName, parse_canary_report, parse_cold_report,
    write_canary_report, write_cold_report,
};
use kui_canary::scene::{ColdTransition, SceneConfig, SceneId, T3Script};
use kui_canary::scenes::{OFFSCREEN_SCENES, build_scene};
use kui_canary::t1::run_t1;
use kui_canary::t1_cold::{BUILT_TRANSITIONS, run_cold_child, run_cold_tier, sample_line};
use kui_canary::t3::display::{DisplayChoice, describe};
use kui_canary::t3::frames::write_frame_log;
use kui_canary::t3::plant::Plant;
use kui_canary::t3::{T3Config, active_displays, run_t3};
use kui_canary::weights::ReplicaWeights;
use kui_perf_schema::Metric;
use tracing_subscriber::EnvFilter;

/// Counting allocator: T1 reports exact per-frame allocations.
#[global_allocator]
static ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

/// The refusal for every scene, script and tier the slim canary does not build.
const NOT_BUILT: &str = "not built in the slim canary";

#[derive(Parser)]
#[command(
    name = "kui-canary",
    about = "KUI v2 replica and canary scenes (RS-01 to RS-08).",
    version
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// List scenes, T3 scripts, cold transitions and the active displays.
    List,
    /// T1: offscreen through kui-perf-harness.
    T1 {
        /// `all`, or comma-separated scenes (`rs01,rs02`).
        #[arg(long, default_value = "all")]
        scene: String,
        /// Override each scene's frame count.
        #[arg(long)]
        frames: Option<u64>,
        /// Report directory.
        #[arg(long, default_value = "target/canary")]
        out_dir: PathBuf,
    },
    /// T1 cold tier (RS-05): K fresh processes per transition; the report gates on the max.
    T1Cold {
        /// `all`, or comma-separated transitions.
        #[arg(long, default_value = "all")]
        transition: String,
        /// Fresh processes per transition.
        #[arg(long, default_value_t = 5)]
        runs: u32,
        /// Report directory.
        #[arg(long, default_value = "target/canary")]
        out_dir: PathBuf,
    },
    /// One RS-05 transition in this process: the `t1-cold` tier's child.
    #[command(hide = true)]
    T1ColdChild {
        /// The transition.
        #[arg(long)]
        transition: String,
    },
    /// T2: headless GPU at 3024x1964 (not built in the slim canary).
    T2 {
        /// `all` (RS-01 and RS-07), or comma-separated scenes.
        #[arg(long, default_value = "all")]
        scene: String,
        /// Report directory.
        #[arg(long, default_value = "target/canary")]
        out_dir: PathBuf,
    },
    /// T3: real windows (owner-run: opens windows).
    T3 {
        /// A catalogued script (`kui-canary list`).
        #[arg(long)]
        script: String,
        /// `low-latency` (Immediate) or `balanced` (Fifo).
        #[arg(long, default_value = "low-latency")]
        profile: String,
        /// The refresh rate of the display the window opens on (120 internal, 75 external on the owner's rig).
        #[arg(long, default_value_t = 120)]
        refresh_hz: u32,
        /// The display-move runs: the refresh rate of the display the window
        /// is dragged onto. The interval starts once its link has ticked at
        /// this rate for 100 ms in a row, and the report is named after it.
        #[arg(long)]
        expect_move_to: Option<u32>,
        /// Override the script's spec duration.
        #[arg(long)]
        seconds: Option<u64>,
        /// Run the 2x-cores loaded-host spinners.
        #[arg(long)]
        loaded_host: bool,
        /// Open the window on this display: its system id
        /// (`CGDirectDisplayID`) or its UUID, as `kui-canary list` prints
        /// them. The window is centred on the display's visible frame (two
        /// windows side by side, or offset), its content shrunk to fit the
        /// whole window inside that frame; no system setting changes. By
        /// default the system places the window. Either way the report
        /// says which display the window read back.
        #[arg(long)]
        display: Option<DisplayChoice>,
        /// Plant a known delay in one stage, `<stage>=<microseconds>`
        /// (`app_work`, `receipt_to_dequeue`, `drawable_wait` or
        /// `drawing_work`; crosshair scripts only), to check the stage
        /// breakdown puts it there.
        #[arg(long)]
        plant: Option<Plant>,
        /// Write one record per frame of the measured interval to this file
        /// (JSON), after the run ends.
        #[arg(long)]
        frames_out: Option<PathBuf>,
        /// Report directory.
        #[arg(long, default_value = "target/canary")]
        out_dir: PathBuf,
    },
    /// Validate every report in a directory.
    Check {
        /// Report directory.
        #[arg(long)]
        dir: PathBuf,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn")),
        )
        .with_target(false)
        .with_writer(std::io::stderr)
        // Colour only a terminal, and not one whose NO_COLOR is set to a
        // non-empty value (https://no-color.org): a redirected run's `.out`
        // file keeps each field as it prints (`kind=CvDisplayLink`), for
        // the T3 checks, and `with_ansi` overrides the subscriber's own
        // NO_COLOR check.
        .with_ansi(
            std::io::stderr().is_terminal()
                && std::env::var_os("NO_COLOR").is_none_or(|value| value.is_empty()),
        )
        .init();
    match Cli::parse().command {
        Command::List => {
            list();
            Ok(())
        }
        Command::T1 {
            scene,
            frames,
            out_dir,
        } => t1(&scene, frames, &out_dir),
        Command::T1Cold {
            transition,
            runs,
            out_dir,
        } => t1_cold(&transition, runs, &out_dir),
        Command::T1ColdChild { transition } => t1_cold_child(&transition),
        Command::T2 { scene, out_dir } => t2(&scene, &out_dir),
        Command::T3 {
            script,
            profile,
            refresh_hz,
            expect_move_to,
            seconds,
            loaded_host,
            display,
            plant,
            frames_out,
            out_dir,
        } => t3(&T3Args {
            script: &script,
            profile: &profile,
            refresh_hz,
            expect_move_to,
            seconds,
            loaded_host,
            display,
            plant,
            frames_out: frames_out.as_deref(),
            out_dir: &out_dir,
        }),
        Command::Check { dir } => check(&dir),
    }
}

/// Whether the registry builds `id` as a frame-loop scene (RS-05 runs only
/// as `t1-cold`'s fresh processes).
fn is_built(id: SceneId) -> bool {
    OFFSCREEN_SCENES.contains(&id)
}

/// The `list` suffix of a scene that `t1` and `t3` do not run.
fn built_marker(id: SceneId) -> String {
    if is_built(id) {
        String::new()
    } else if id == SceneId::Rs05 {
        " (fresh processes: `t1-cold`)".to_owned()
    } else {
        format!(" ({NOT_BUILT})")
    }
}

/// Refuse a scene `t1` and `t3` cannot run.
fn ensure_built(id: SceneId) -> Result<()> {
    if is_built(id) {
        return Ok(());
    }
    if id == SceneId::Rs05 {
        bail!(
            "{} {} has no frame loop: run its fresh processes with `kui-canary t1-cold`",
            id.code(),
            id.name()
        );
    }
    let built: Vec<&str> = OFFSCREEN_SCENES.iter().map(|id| id.short()).collect();
    bail!(
        "{} {} is {NOT_BUILT}; built scenes: {}",
        id.code(),
        id.name(),
        built.join(", ")
    )
}

fn list() {
    println!("scenes:");
    for id in SceneId::ALL {
        println!(
            "  {} {:<4} {}{}",
            id.code(),
            id.short(),
            id.name(),
            built_marker(id)
        );
    }
    println!("t3 scripts:");
    for script in T3Script::CATALOG {
        println!(
            "  {:<22} {} ({} s){}",
            script.label(),
            script.scene().code(),
            script.default_duration().as_secs(),
            built_marker(script.scene())
        );
    }
    println!("cold transitions (RS-05 `t1-cold`):");
    for transition in ColdTransition::ALL {
        let marker = if BUILT_TRANSITIONS.contains(&transition) {
            String::new()
        } else {
            format!(" ({NOT_BUILT})")
        };
        println!("  {}{marker}", transition.name());
    }
    println!("displays (`t3 --display <id|uuid>`):");
    let displays = active_displays();
    if displays.is_empty() {
        println!("  none listed");
    }
    for display in &displays {
        println!("  {}", describe(display));
    }
}

/// Every scene `selector` names; an unbuilt one refuses the whole selection.
fn scene_ids(selector: &str) -> Result<Vec<SceneId>> {
    if selector == "all" {
        return Ok(OFFSCREEN_SCENES.to_vec());
    }
    selector
        .split(',')
        .map(|part| {
            let id = SceneId::parse(part).with_context(|| format!("unknown scene `{part}`"))?;
            ensure_built(id)?;
            Ok(id)
        })
        .collect()
}

fn t1(selector: &str, frames: Option<u64>, out_dir: &Path) -> Result<()> {
    let ids = scene_ids(selector)?;
    std::fs::create_dir_all(out_dir)?;
    let weights = ReplicaWeights::calibrated();
    for id in ids {
        let scene = build_scene(id, SceneConfig::t1(weights.clone()))
            .with_context(|| format!("{} {} is {NOT_BUILT}", id.code(), id.name()))?;
        let report = run_t1(&scene, frames.unwrap_or_else(|| scene.frames()))?;
        let path = out_dir.join(format!("t1-{}.json", id.short()));
        write_canary_report(&path, &report)?;
        eprintln!("kui-canary: {} T1 -> {}", id.code(), path.display());
    }
    Ok(())
}

/// Every transition `selector` names; `all` is every built one, and an
/// unbuilt name refuses the whole selection before any child runs.
fn transitions(selector: &str) -> Result<Vec<ColdTransition>> {
    if selector == "all" {
        return Ok(BUILT_TRANSITIONS.to_vec());
    }
    selector
        .split(',')
        .map(|part| {
            let transition = ColdTransition::parse(part)
                .with_context(|| format!("unknown transition `{part}`"))?;
            ensure!(
                BUILT_TRANSITIONS.contains(&transition),
                "{} transition {} is {NOT_BUILT}",
                SceneId::Rs05.code(),
                transition.name()
            );
            Ok(transition)
        })
        .collect()
}

/// RS-05's fresh-process tier: `runs` child processes per transition.
fn t1_cold(selector: &str, runs: u32, out_dir: &Path) -> Result<()> {
    let selected = transitions(selector)?;
    let exe = std::env::current_exe().context("locating kui-canary for the cold children")?;
    std::fs::create_dir_all(out_dir)?;
    let weights = ReplicaWeights::calibrated();
    for transition in selected {
        let report = run_cold_tier(&exe, transition, runs, &weights)?;
        let path = out_dir.join(format!("t1cold-{}.json", transition.name()));
        write_cold_report(&path, &report)?;
        eprintln!(
            "kui-canary: {} {}: max {} ns, median {} ns over {} processes; \
             compiles frame-path {} worker {}, scans ui {} render {} (maxima) -> {}",
            SceneId::Rs05.code(),
            transition.name(),
            report.total_ns.max,
            report.total_ns.p50,
            report.runs,
            report.counts.frame_path_compiles,
            report.counts.worker_compiles,
            report.counts.ui_thread_scans,
            report.counts.render_thread_scans,
            path.display()
        );
    }
    Ok(())
}

/// One transition in this process; the tagged sample goes to stdout.
fn t1_cold_child(transition: &str) -> Result<()> {
    let transition = ColdTransition::parse(transition)
        .with_context(|| format!("unknown transition `{transition}`"))?;
    let sample = run_cold_child(transition, &ReplicaWeights::calibrated())?;
    println!("{}", sample_line(&sample)?);
    Ok(())
}

/// The headless GPU tier refuses in every build, `gpu-timing` included.
fn t2(_selector: &str, _out_dir: &Path) -> Result<()> {
    bail!("T2 (headless GPU at 3024x1964) is {NOT_BUILT}")
}

/// `kui-canary t3`'s options.
struct T3Args<'a> {
    script: &'a str,
    profile: &'a str,
    refresh_hz: u32,
    expect_move_to: Option<u32>,
    seconds: Option<u64>,
    loaded_host: bool,
    display: Option<DisplayChoice>,
    plant: Option<Plant>,
    frames_out: Option<&'a Path>,
    out_dir: &'a Path,
}

fn t3(args: &T3Args<'_>) -> Result<()> {
    let &T3Args {
        script,
        profile,
        refresh_hz,
        expect_move_to,
        seconds,
        loaded_host,
        ref display,
        plant,
        frames_out,
        out_dir,
    } = args;
    // Checked first, so a refused move never reaches `run_t3`. The CLI test
    // runs it on `table_wheel`, a built scene, with `NO_WINDOWS_ENV` set, so a
    // lost check ends in that guard's refusal, not in a window.
    if expect_move_to == Some(refresh_hz) {
        bail!(
            "--expect-move-to {refresh_hz} equals --refresh-hz: a move between displays of one \
             rate cannot be seen in the link period"
        );
    }
    let script = T3Script::parse(script)
        .with_context(|| format!("unknown script `{script}`; see `kui-canary list`"))?;
    ensure_built(script.scene())
        .with_context(|| format!("T3 script {} cannot run", script.label()))?;
    let profile = ProfileName::parse(profile).context("profile is low-latency or balanced")?;
    let config = T3Config {
        script,
        profile: profile.profile(),
        refresh_hz,
        expect_move_to,
        duration: seconds.map_or_else(|| script.default_duration(), Duration::from_secs),
        loaded_host,
        weights: ReplicaWeights::calibrated(),
        display: display.clone(),
        keep_frames: frames_out.is_some(),
        plant,
    };
    std::fs::create_dir_all(out_dir)?;
    let run = run_t3(&config)?;
    let report = run.report;
    let loaded = if loaded_host { "-loaded" } else { "" };
    let planted = plant.map_or_else(String::new, |plant| {
        format!("-plant-{}-{}us", plant.stage.stage().name(), plant.delay_us)
    });
    let measured_hz = expect_move_to.unwrap_or(refresh_hz);
    let path = out_dir.join(format!(
        "t3-{}-{}-{measured_hz}hz{loaded}{planted}.json",
        script.label(),
        profile.name()
    ));
    write_canary_report(&path, &report)?;
    eprintln!("kui-canary: T3 {} -> {}", script.label(), path.display());
    if let Metric::Measured(extras) = &report.windowed
        && let Some(note) = extras.off_grid.note()
    {
        eprintln!("kui-canary: T3 {}: {note}", script.label());
    }
    if let Metric::Measured(extras) = &report.windowed {
        eprintln!(
            "kui-canary: T3 {}: {}",
            script.label(),
            extras.latch.summary()
        );
    }
    if let (Some(frames_out), Some(frames)) = (frames_out, &run.frames) {
        write_frame_log(frames_out, frames)?;
        eprintln!(
            "kui-canary: T3 {} frames ({}) -> {}",
            script.label(),
            frames.frames.len(),
            frames_out.display()
        );
    }
    Ok(())
}

/// Every run and cold-tier report in `dir`, validated.
fn load_reports(dir: &Path) -> Result<(Vec<CanaryRunReport>, Vec<ColdTierReport>)> {
    let mut runs = Vec::new();
    let mut colds = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_owned();
        let is_json = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("json"));
        if !is_json {
            continue;
        }
        let text = std::fs::read_to_string(&path)?;
        if name.starts_with("t1cold-") {
            colds.push(parse_cold_report(&text).with_context(|| path.display().to_string())?);
        } else if name.starts_with("t1-") || name.starts_with("t2-") || name.starts_with("t3-") {
            runs.push(parse_canary_report(&text).with_context(|| path.display().to_string())?);
        }
    }
    Ok((runs, colds))
}

fn check(dir: &Path) -> Result<()> {
    let (runs, colds) = load_reports(dir)?;
    if runs.is_empty() && colds.is_empty() {
        bail!("no canary reports in {}", dir.display());
    }
    eprintln!(
        "kui-canary: {} run reports and {} cold-tier reports are valid",
        runs.len(),
        colds.len()
    );
    Ok(())
}
