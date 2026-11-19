//! The JSON report, and `gpu --compare`: the per-PR GPU rows of two reports
//! side by side. Advisory only (renderer-spine ruling 11): nothing here
//! gates.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

use crate::preflight::Preflight;
use crate::report::RunReport;

/// The device a report was taken on.
#[derive(Clone, Debug, Default, Serialize)]
pub struct Environment {
    pub adapter: String,
    pub backend: String,
    pub driver: String,
    pub timestamp_query: bool,
    pub mappable_primary_buffers: bool,
    pub timestamp_period_ns: f32,
    pub os: String,
    pub cpu: String,
}

impl Environment {
    pub fn of(device: &wgpu::Device, queue: &wgpu::Queue, info: &wgpu::AdapterInfo) -> Self {
        let features = device.features();
        Self {
            adapter: info.name.clone(),
            backend: format!("{:?}", info.backend),
            driver: info.driver.clone(),
            timestamp_query: features.contains(wgpu::Features::TIMESTAMP_QUERY),
            mappable_primary_buffers: features.contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS),
            timestamp_period_ns: queue.get_timestamp_period(),
            os: sysctl("kern.osproductversion"),
            cpu: sysctl("machdep.cpu.brand_string"),
        }
    }
}

fn sysctl(name: &str) -> String {
    std::process::Command::new("/usr/sbin/sysctl")
        .args(["-n", name])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_owned())
        .unwrap_or_default()
}

/// The whole report.
#[derive(Serialize)]
pub struct Report<'a> {
    pub tool: &'static str,
    pub command: Vec<String>,
    /// The `NO GPU ADAPTER` or `PREFLIGHT REFUSED` banner (then no runs).
    pub banner: Option<String>,
    /// What the preflight saw (`None` with `--preflight off`).
    pub preflight: Option<Preflight>,
    pub environment: Option<Environment>,
    pub runs: &'a [RunReport],
}

pub fn write(path: &Path, report: &Report<'_>) -> Result<(), String> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    let text = serde_json::to_string_pretty(report).map_err(|e| e.to_string())?;
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))
}

fn read(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// What makes two runs the same run: scene, rate, mode, format, target
/// size and resolve placement.
fn key(run: &Value) -> String {
    format!(
        "{} {} {} {} {} {} {}",
        run["scene"].as_str().unwrap_or("?"),
        run["target_hz"]
            .as_f64()
            .map_or_else(|| "back-to-back".to_owned(), |hz| format!("paced@{hz:.0}")),
        run["mode"].as_str().unwrap_or("?"),
        run["format"].as_str().unwrap_or("?"),
        run["retained"],
        run["drawable"],
        run["placement"].as_str().unwrap_or("?"),
    )
}

/// Why two runs' numbers must not be compared: either run INVALID or
/// LOADED, either clock label `unknown` (its probes disagree), or their
/// clock labels differ.
fn not_comparable(base: &Value, head: &Value) -> Vec<String> {
    let mut why = Vec::new();
    if [base, head].iter().any(|r| r["valid"] == false) {
        why.push("INVALID".to_owned());
    }
    if [base, head].iter().any(|r| r["loaded"] == true) {
        why.push("LOADED".to_owned());
    }
    let label = |r: &Value| {
        r["clock"]["label"]
            .as_str()
            .unwrap_or("inconclusive")
            .to_owned()
    };
    let (a, b) = (label(base), label(head));
    if a == "unknown" || b == "unknown" {
        why.push("clock unknown".to_owned());
    } else if a != b {
        why.push(format!("clock {a} vs {b}"));
    }
    why
}

/// The head report's runs against the base's, run by run.
///
/// A run matches by scene, target rate, loop mode, format, target sizes and
/// placement. Each line gives the GPU p50 from timestamps and from the
/// bracket and the CPU frame p50, with each side's validity, clock label,
/// load and timestamp faults (degenerate, stale, failed polls).
pub fn compare(base: &Path, head: &Path) -> Result<String, String> {
    let (base, head) = (read(base)?, read(head)?);
    let empty = Vec::new();
    let base_runs = base["runs"].as_array().unwrap_or(&empty);
    let mut out = String::from(
        "advisory: GPU rows are not gated (renderer-spine ruling 11)\n\
         run                                                  gpu p50 base -> head      cb p50 base -> head       cpu frame p50 base -> head\n",
    );
    for run in head["runs"].as_array().unwrap_or(&empty) {
        let k = key(run);
        let Some(old) = base_runs.iter().find(|b| key(b) == k) else {
            let _ = writeln!(out, "{k:<52} (no base run)");
            continue;
        };
        let labels = |r: &Value| {
            format!(
                "{} clock={} load={:.1} degenerate={} stale={} poll_errors={}",
                if r["valid"] == false {
                    "INVALID"
                } else {
                    "valid"
                },
                r["clock"]["label"].as_str().unwrap_or("?"),
                r["load_after"].as_f64().unwrap_or(f64::NAN),
                r["gpu"]["ts_degenerate"].as_u64().unwrap_or(0),
                r["gpu"]["ts_stale"].as_u64().unwrap_or(0),
                r["gpu"]["poll_errors"].as_u64().unwrap_or(0),
            )
        };
        let why = not_comparable(old, run);
        if !why.is_empty() {
            let _ = writeln!(
                out,
                "{k:<52} not comparable ({}) | base {} | head {}",
                why.join(", "),
                labels(old),
                labels(run)
            );
            continue;
        }
        let cell = |v: &Value, path: &[&str]| path.iter().fold(v, |v, p| &v[*p]).as_f64();
        let col = |path: &[&str]| match (cell(old, path), cell(run, path)) {
            (Some(a), Some(b)) if a > 0.0 => {
                format!("{a:.3} -> {b:.3} ({:+.1}%)", (b / a - 1.0) * 100.0)
            }
            (a, b) => format!("{a:?} -> {b:?}"),
        };
        let _ = writeln!(
            out,
            "{k:<52} {:<25} {:<25} {} | base {} | head {}",
            col(&["gpu", "frame_ms", "p50"]),
            col(&["gpu", "cb_frame_ms", "p50"]),
            col(&["cpu_us", "frame", "p50"]),
            labels(old),
            labels(run),
        );
    }
    Ok(out)
}
