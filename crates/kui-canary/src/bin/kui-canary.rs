//! `kui-canary`: run the V0 replica and canary scenes and check their reports.
//!
//! The slim canary builds RS-01 to RS-03 with T1 and T3. The RS-05 cold tier
//! (`t1-cold`) and the headless GPU tier (`t2`) keep their subcommands but
//! refuse to run, and `t1`/`t3` refuse scenes the registry does not build.

use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use kui_canary::report::{
    CanaryRunReport, ColdTierReport, ProfileName, parse_canary_report, parse_cold_report,
    write_canary_report,
};
use kui_canary::scene::{ColdTransition, SceneConfig, SceneId, T3Script};
use kui_canary::scenes::{OFFSCREEN_SCENES, build_scene};
use kui_canary::t1::run_t1;
use kui_canary::t3::{T3Config, run_t3};
use kui_canary::weights::ReplicaWeights;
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
    /// List scenes, T3 scripts and cold transitions.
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
    /// T1 cold tier (RS-05): K fresh processes per transition (not built in the slim canary).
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
        /// `low-latency` (Immediate on ProMotion) or `balanced` (Fifo).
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
        Command::T2 { scene, out_dir } => t2(&scene, &out_dir),
        Command::T3 {
            script,
            profile,
            refresh_hz,
            expect_move_to,
            seconds,
            loaded_host,
            out_dir,
        } => t3(
            &script,
            &profile,
            refresh_hz,
            expect_move_to,
            seconds,
            loaded_host,
            &out_dir,
        ),
        Command::Check { dir } => check(&dir),
    }
}

/// Whether the registry builds `id` (RS-05's process tier is not built either).
fn is_built(id: SceneId) -> bool {
    OFFSCREEN_SCENES.contains(&id)
}

/// The `list` suffix of an unbuilt scene or script.
fn built_marker(id: SceneId) -> String {
    if is_built(id) {
        String::new()
    } else {
        format!(" ({NOT_BUILT})")
    }
}

/// Refuse a scene the slim canary does not build.
fn ensure_built(id: SceneId) -> Result<()> {
    if is_built(id) {
        return Ok(());
    }
    let tier = if id == SceneId::Rs05 {
        " (the fresh-process `t1-cold` tier)"
    } else {
        ""
    };
    let built: Vec<&str> = OFFSCREEN_SCENES.iter().map(|id| id.short()).collect();
    bail!(
        "{} {}{tier} is {NOT_BUILT}; built scenes: {}",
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
    println!("cold transitions (RS-05 `t1-cold`, {NOT_BUILT}):");
    for transition in ColdTransition::ALL {
        println!("  {}", transition.name());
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

fn transitions(selector: &str) -> Result<Vec<ColdTransition>> {
    if selector == "all" {
        return Ok(ColdTransition::ALL.to_vec());
    }
    selector
        .split(',')
        .map(|part| {
            ColdTransition::parse(part).with_context(|| format!("unknown transition `{part}`"))
        })
        .collect()
}

/// RS-05's fresh-process tier: the arguments are checked, the tier refuses.
fn t1_cold(selector: &str, _runs: u32, _out_dir: &Path) -> Result<()> {
    transitions(selector)?;
    bail!(
        "{} {} (the fresh-process `t1-cold` tier) is {NOT_BUILT}",
        SceneId::Rs05.code(),
        SceneId::Rs05.name()
    )
}

/// The headless GPU tier refuses in every build, `gpu-timing` included.
fn t2(_selector: &str, _out_dir: &Path) -> Result<()> {
    bail!("T2 (headless GPU at 3024x1964) is {NOT_BUILT}")
}

fn t3(
    script: &str,
    profile: &str,
    refresh_hz: u32,
    expect_move_to: Option<u32>,
    seconds: Option<u64>,
    loaded_host: bool,
    out_dir: &Path,
) -> Result<()> {
    // Checked first: the CLI test runs this with a script the slim canary
    // does not build, so a lost check ends in that refusal, not in a window.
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
    };
    std::fs::create_dir_all(out_dir)?;
    let report = run_t3(&config)?;
    let loaded = if loaded_host { "-loaded" } else { "" };
    let measured_hz = expect_move_to.unwrap_or(refresh_hz);
    let path = out_dir.join(format!(
        "t3-{}-{}-{measured_hz}hz{loaded}.json",
        script.label(),
        profile.name()
    ));
    write_canary_report(&path, &report)?;
    eprintln!("kui-canary: T3 {} -> {}", script.label(), path.display());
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
