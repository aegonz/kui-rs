//! The JSON report, and `compare`: the per-PR GPU rows of two reports side
//! by side. Advisory only (renderer-spine ruling 11): nothing here gates.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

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
    /// The `NO GPU ADAPTER` banner when no adapter was found (then no runs).
    pub banner: Option<String>,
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

fn key(run: &Value) -> String {
    format!(
        "{} {} {} {}",
        run["scene"].as_str().unwrap_or("?"),
        run["pace"].as_str().unwrap_or("?"),
        run["mode"].as_str().unwrap_or("?"),
        run["format"].as_str().unwrap_or("?"),
    )
}

/// The head report's runs against the base's, by scene, pace, mode and
/// format: GPU p50 from timestamps and from the bracket, and CPU frame p50.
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
        let cell = |v: &Value, path: &[&str]| path.iter().fold(v, |v, p| &v[*p]).as_f64();
        let col = |path: &[&str]| match (cell(old, path), cell(run, path)) {
            (Some(a), Some(b)) if a > 0.0 => {
                format!("{a:.3} -> {b:.3} ({:+.1}%)", (b / a - 1.0) * 100.0)
            }
            (a, b) => format!("{a:?} -> {b:?}"),
        };
        let _ = writeln!(
            out,
            "{k:<52} {:<25} {:<25} {}",
            col(&["gpu", "frame_ms", "p50"]),
            col(&["gpu", "cb_frame_ms", "p50"]),
            col(&["cpu_us", "frame", "p50"]),
        );
    }
    Ok(out)
}
