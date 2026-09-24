//! Capture provenance and the comparability rules of QA-02.
//!
//! A measurement is only comparable with a baseline captured under a
//! matching identity. Allocation counts need the same target and toolchain.
//! Timing also needs the same OS, CPU, core count, build profile,
//! calibration ID and, when recorded, GPU adapter. Unknown or empty values
//! never match, so an uncalibrated capture can never pass as calibrated.

use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::metric::{Metric, NotCapturedReason};

/// Placeholder for a value a probe could not determine. It never matches.
pub const UNKNOWN: &str = "unknown";

/// Environment variable naming the calibrated host.
pub const CALIBRATION_ID_ENV: &str = "KUI_PERFCHECK_CALIBRATION_ID";

/// The wgpu adapter, recorded when GPU-derived timing is compared.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GpuAdapterIdentity {
    /// `wgpu::AdapterInfo::name`.
    pub name: String,
    /// `wgpu::AdapterInfo::vendor`.
    pub vendor: u32,
    /// `wgpu::AdapterInfo::device`.
    pub device: u32,
    /// `wgpu::AdapterInfo::driver`.
    pub driver: String,
    /// `wgpu::AdapterInfo::driver_info`.
    pub driver_info: String,
    /// `wgpu::AdapterInfo::backend`, as text.
    pub backend: String,
}

/// Where, how and from what source a document was captured.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaptureIdentity {
    /// `git rev-parse HEAD`, or `UNKNOWN`.
    pub git_sha: String,
    /// Tracked files differed from `HEAD` (true when git was unavailable).
    pub git_dirty: bool,
    /// `rustc -vV` release, for example `1.96.0`.
    pub rustc_release: String,
    /// `rustc -vV` commit hash.
    pub rustc_commit_hash: String,
    /// `rustc -vV` host triple.
    pub target_triple: String,
    /// `std::env::consts::OS`.
    pub os: String,
    /// `std::env::consts::ARCH`.
    pub arch: String,
    /// `uname -r`.
    pub os_version: String,
    /// `sysctl machdep.cpu.brand_string`, or the `/proc/cpuinfo` model name.
    pub cpu_brand: String,
    /// Logical cores; 0 when unknown.
    pub logical_cores: u32,
    /// Cargo profile of the measured code: `release`, `bench` or `debug`.
    pub build_profile: String,
    /// `KUI_PERFCHECK_CALIBRATION_ID` at capture time.
    pub calibration_id: Metric<String>,
    /// Capture time in seconds since the Unix epoch.
    pub captured_at_unix_s: u64,
    /// The GPU adapter, when the run measured GPU-derived timing.
    pub gpu: Metric<GpuAdapterIdentity>,
}

/// One identity field that differs, or is unknown on either side.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct IdentityMismatch {
    /// The field name.
    pub field: &'static str,
    /// The baseline's value.
    pub baseline: String,
    /// The current value.
    pub current: String,
}

/// Which global allocator a run used.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AllocatorMode {
    /// `kui::alloc_counter::SystemCountingAllocator`: counts are real.
    Counting,
    /// Any other allocator (for example dhat): the counters stay at zero.
    NotCounting,
}

/// How per-frame values relate to frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameBoundary {
    /// The driver owns each frame boundary (offscreen).
    Exact,
    /// Values are the latest store a sampler observed (windowed).
    StoreLast,
}

/// Measurement capabilities of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Instrumentation {
    /// The global allocator.
    pub allocator: AllocatorMode,
    /// The frame boundary of per-frame values.
    pub frame_boundary: FrameBoundary,
}

/// The `rustc -vV` fields an identity records.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RustcVersion {
    /// The `release:` line.
    pub release: String,
    /// The `commit-hash:` line.
    pub commit_hash: String,
    /// The `host:` line.
    pub host: String,
}

/// Parse `rustc -vV` output; `None` unless all three fields are present.
pub fn parse_rustc_verbose(output: &str) -> Option<RustcVersion> {
    let field = |name: &str| {
        output
            .lines()
            .find_map(|line| line.strip_prefix(name))
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    Some(RustcVersion {
        release: field("release:")?,
        commit_hash: field("commit-hash:")?,
        host: field("host:")?,
    })
}

/// The first `model name` of a `/proc/cpuinfo` dump.
pub fn parse_cpuinfo_model(cpuinfo: &str) -> Option<String> {
    cpuinfo.lines().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        let value = value.trim();
        (key.trim() == "model name" && !value.is_empty()).then(|| value.to_owned())
    })
}

/// `KUI_PERFCHECK_CALIBRATION_ID`, trimmed; `None` when unset or empty.
pub fn calibration_id_from_env() -> Option<String> {
    std::env::var(CALIBRATION_ID_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// `field: baseline -> current` for every mismatch, joined by `; `.
pub fn describe_mismatches(mismatches: &[IdentityMismatch]) -> String {
    mismatches
        .iter()
        .map(|mismatch| {
            format!(
                "{}: {} -> {}",
                mismatch.field, mismatch.baseline, mismatch.current
            )
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// Run `program args` and return its stdout when it succeeds.
pub(crate) fn command_stdout(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

impl CaptureIdentity {
    /// Probe this process's identity.
    ///
    /// `build_profile` names the profile of the measured code, and
    /// `calibration_id` usually comes from `calibration_id_from_env`.
    ///
    /// `git_sha`, `git_dirty` and the `rustc -vV` fields resolve from the
    /// process working directory: git reads the repository that contains
    /// it, and rustup picks `rustc` from the nearest `rust-toolchain.toml`
    /// unless `RUSTUP_TOOLCHAIN` overrides it (`cargo run` sets it for the
    /// child process). Start harness and canary runs from inside the
    /// repository (normally its root); outside it they record `unknown` or
    /// the wrong provenance. `git_sha` and `git_dirty` are provenance only
    /// and never matched. The rustc fields are matched, so a toolchain
    /// resolved from the wrong directory can refuse a valid comparison or
    /// allow a wrong one.
    pub fn detect(
        build_profile: &str,
        calibration_id: Option<String>,
        gpu: Metric<GpuAdapterIdentity>,
    ) -> Self {
        let rustc =
            command_stdout("rustc", &["-vV"]).and_then(|output| parse_rustc_verbose(&output));
        let (rustc_release, rustc_commit_hash, target_triple) = rustc.map_or_else(
            || (UNKNOWN.to_owned(), UNKNOWN.to_owned(), UNKNOWN.to_owned()),
            |version| (version.release, version.commit_hash, version.host),
        );
        // Every git call passes `--no-optional-locks`. Parallel sessions
        // share one checkout, and a plain `git status` may take
        // `index.lock` to refresh the index's stat cache, which would make
        // a concurrent `git add` or `git commit` fail. The flag skips that
        // optional refresh and changes no output.
        Self {
            git_sha: trimmed_or_unknown(command_stdout(
                "git",
                &["--no-optional-locks", "rev-parse", "HEAD"],
            )),
            git_dirty: command_stdout(
                "git",
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain",
                    "--untracked-files=no",
                ],
            )
            .is_none_or(|status| !status.trim().is_empty()),
            rustc_release,
            rustc_commit_hash,
            target_triple,
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            os_version: trimmed_or_unknown(command_stdout("uname", &["-r"])),
            cpu_brand: detect_cpu_brand(),
            logical_cores: std::thread::available_parallelism()
                .map_or(0, |cores| u32::try_from(cores.get()).unwrap_or(u32::MAX)),
            build_profile: build_profile.to_owned(),
            calibration_id: Metric::from_option(
                calibration_id,
                NotCapturedReason::CalibrationIdUnset,
            ),
            captured_at_unix_s: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs()),
            gpu,
        }
    }

    /// Fields that must match before allocation counts are comparable.
    pub fn allocation_mismatches(&self, current: &Self) -> Vec<IdentityMismatch> {
        let mut out = Vec::new();
        check(
            &mut out,
            "target_triple",
            &self.target_triple,
            &current.target_triple,
        );
        check(
            &mut out,
            "rustc_release",
            &self.rustc_release,
            &current.rustc_release,
        );
        check(
            &mut out,
            "rustc_commit_hash",
            &self.rustc_commit_hash,
            &current.rustc_commit_hash,
        );
        out
    }

    /// Target fields (`target_triple`, `os`, `arch`) that are known on both
    /// sides and differ: evidence that `current` is another target.
    ///
    /// Unlike `allocation_mismatches` and `timing_mismatches`, which fail
    /// closed and report an unknown value as a mismatch, this reports only
    /// positive evidence. An unknown value says nothing about the target,
    /// so a caller keeps such a capture in the comparison, where the
    /// fail-closed rules make it a re-seed. `kui-perfcheck` uses it to treat
    /// a baseline as belonging to one target, and kui-canary applies the
    /// same rule.
    pub fn target_mismatches(&self, current: &Self) -> Vec<IdentityMismatch> {
        [
            ("target_triple", &self.target_triple, &current.target_triple),
            ("os", &self.os, &current.os),
            ("arch", &self.arch, &current.arch),
        ]
        .into_iter()
        .filter(|(_, baseline, current)| {
            is_known(baseline) && is_known(current) && baseline != current
        })
        .map(|(field, baseline, current)| IdentityMismatch {
            field,
            baseline: baseline.clone(),
            current: current.clone(),
        })
        .collect()
    }

    /// Fields that must match before timing is comparable (a superset of
    /// `allocation_mismatches`).
    pub fn timing_mismatches(&self, current: &Self) -> Vec<IdentityMismatch> {
        let mut out = self.allocation_mismatches(current);
        check(&mut out, "os", &self.os, &current.os);
        check(&mut out, "arch", &self.arch, &current.arch);
        check(&mut out, "cpu_brand", &self.cpu_brand, &current.cpu_brand);
        check(
            &mut out,
            "logical_cores",
            &cores_text(self.logical_cores),
            &cores_text(current.logical_cores),
        );
        check(
            &mut out,
            "build_profile",
            &self.build_profile,
            &current.build_profile,
        );
        check(
            &mut out,
            "calibration_id",
            metric_text(&self.calibration_id),
            metric_text(&current.calibration_id),
        );
        if self.gpu != current.gpu {
            out.push(IdentityMismatch {
                field: "gpu",
                baseline: gpu_text(&self.gpu),
                current: gpu_text(&current.gpu),
            });
        }
        out
    }
}

fn is_known(value: &str) -> bool {
    !value.is_empty() && value != UNKNOWN
}

fn check(out: &mut Vec<IdentityMismatch>, field: &'static str, baseline: &str, current: &str) {
    let matches = is_known(baseline) && is_known(current) && baseline == current;
    if !matches {
        out.push(IdentityMismatch {
            field,
            baseline: baseline.to_owned(),
            current: current.to_owned(),
        });
    }
}

fn cores_text(cores: u32) -> String {
    if cores == 0 {
        UNKNOWN.to_owned()
    } else {
        cores.to_string()
    }
}

fn metric_text(metric: &Metric<String>) -> &str {
    metric.measured().map_or(UNKNOWN, String::as_str)
}

fn gpu_text(gpu: &Metric<GpuAdapterIdentity>) -> String {
    match gpu {
        Metric::Measured(adapter) => format!(
            "{} ({}, driver {} {})",
            adapter.name, adapter.backend, adapter.driver, adapter.driver_info
        ),
        Metric::NotCaptured(reason) => format!("not captured ({reason:?})"),
    }
}

fn trimmed_or_unknown(output: Option<String>) -> String {
    output
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| UNKNOWN.to_owned())
}

fn detect_cpu_brand() -> String {
    let brand = if cfg!(target_os = "macos") {
        command_stdout("sysctl", &["-n", "machdep.cpu.brand_string"])
    } else {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .and_then(|cpuinfo| parse_cpuinfo_model(&cpuinfo))
    };
    trimmed_or_unknown(brand)
}

/// The fixture identity used by unit tests in this crate.
#[cfg(test)]
pub(crate) fn test_identity() -> CaptureIdentity {
    serde_json::from_str(include_str!("../tests/fixtures/identity_m4pro.json"))
        .expect("identity fixture parses")
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUSTC_VV: &str = "rustc 1.96.0 (0123456789 2026-08-06)\n\
        binary: rustc\n\
        commit-hash: 0000000000000000000000000000000000000196\n\
        commit-date: 2026-08-06\n\
        host: aarch64-apple-darwin\n\
        release: 1.96.0\n\
        LLVM version: 20.1.8\n";

    fn fields(mismatches: &[IdentityMismatch]) -> Vec<&'static str> {
        mismatches.iter().map(|mismatch| mismatch.field).collect()
    }

    #[test]
    fn parses_rustc_verbose_output() {
        assert_eq!(
            parse_rustc_verbose(RUSTC_VV),
            Some(RustcVersion {
                release: "1.96.0".to_owned(),
                commit_hash: "0000000000000000000000000000000000000196".to_owned(),
                host: "aarch64-apple-darwin".to_owned(),
            })
        );
        assert_eq!(parse_rustc_verbose("rustc 1.96.0\nrelease: 1.96.0\n"), None);
    }

    #[test]
    fn parses_the_cpuinfo_model_name() {
        let cpuinfo = "processor\t: 0\nvendor_id\t: AuthenticAMD\nmodel name\t: AMD EPYC 7B13\n";
        assert_eq!(
            parse_cpuinfo_model(cpuinfo),
            Some("AMD EPYC 7B13".to_owned())
        );
        assert_eq!(parse_cpuinfo_model("processor\t: 0\n"), None);
    }

    #[test]
    fn identical_calibrated_identities_match() {
        let identity = test_identity();
        assert!(identity.timing_mismatches(&identity).is_empty());
        assert!(identity.allocation_mismatches(&identity).is_empty());
    }

    #[test]
    fn provenance_fields_never_block_comparison() {
        let baseline = test_identity();
        let current = CaptureIdentity {
            git_sha: "0".repeat(40),
            git_dirty: true,
            os_version: "27.1.0".to_owned(),
            captured_at_unix_s: 1,
            ..baseline.clone()
        };
        assert!(baseline.timing_mismatches(&current).is_empty());
    }

    #[test]
    fn a_different_cpu_blocks_timing_but_not_allocation() {
        let baseline = test_identity();
        let current = CaptureIdentity {
            cpu_brand: "Apple M1".to_owned(),
            ..baseline.clone()
        };
        assert_eq!(fields(&baseline.timing_mismatches(&current)), ["cpu_brand"]);
        assert!(baseline.allocation_mismatches(&current).is_empty());
    }

    #[test]
    fn a_toolchain_change_blocks_both() {
        let baseline = test_identity();
        let current = CaptureIdentity {
            rustc_release: "1.97.0".to_owned(),
            rustc_commit_hash: "0000000000000000000000000000000000000197".to_owned(),
            ..baseline.clone()
        };
        assert_eq!(
            fields(&baseline.allocation_mismatches(&current)),
            ["rustc_release", "rustc_commit_hash"]
        );
        assert_eq!(baseline.timing_mismatches(&current).len(), 2);
    }

    #[test]
    fn an_uncalibrated_capture_never_matches_for_timing() {
        let uncalibrated = CaptureIdentity {
            calibration_id: Metric::NotCaptured(NotCapturedReason::CalibrationIdUnset),
            ..test_identity()
        };
        assert_eq!(
            fields(&uncalibrated.timing_mismatches(&uncalibrated)),
            ["calibration_id"]
        );
        assert!(uncalibrated.allocation_mismatches(&uncalibrated).is_empty());
    }

    #[test]
    fn unknown_values_fail_closed() {
        let unknown = CaptureIdentity {
            cpu_brand: UNKNOWN.to_owned(),
            logical_cores: 0,
            ..test_identity()
        };
        assert_eq!(
            fields(&unknown.timing_mismatches(&unknown)),
            ["cpu_brand", "logical_cores"]
        );
    }

    #[test]
    fn a_gpu_adapter_change_blocks_timing() {
        let adapter = GpuAdapterIdentity {
            name: "Apple M4 Pro".to_owned(),
            vendor: 0,
            device: 0,
            driver: String::new(),
            driver_info: String::new(),
            backend: "Metal".to_owned(),
        };
        let baseline = CaptureIdentity {
            gpu: Metric::Measured(adapter),
            ..test_identity()
        };
        assert_eq!(
            fields(&baseline.timing_mismatches(&test_identity())),
            ["gpu"]
        );
    }

    #[test]
    fn target_mismatches_report_only_known_differing_target_fields() {
        let baseline = test_identity();
        let other_host = CaptureIdentity {
            cpu_brand: "Apple M1".to_owned(),
            logical_cores: 8,
            rustc_release: "1.97.0".to_owned(),
            calibration_id: Metric::NotCaptured(NotCapturedReason::CalibrationIdUnset),
            ..baseline.clone()
        };
        assert!(
            baseline.target_mismatches(&other_host).is_empty(),
            "another host or toolchain of the same target is the same target"
        );
        let linux = CaptureIdentity {
            target_triple: "x86_64-unknown-linux-gnu".to_owned(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            ..baseline.clone()
        };
        assert_eq!(
            fields(&baseline.target_mismatches(&linux)),
            ["target_triple", "os", "arch"]
        );
        assert_eq!(
            baseline.target_mismatches(&linux)[1],
            IdentityMismatch {
                field: "os",
                baseline: "macos".to_owned(),
                current: "linux".to_owned(),
            }
        );
        for unknown in [
            CaptureIdentity {
                target_triple: UNKNOWN.to_owned(),
                ..baseline.clone()
            },
            CaptureIdentity {
                os: String::new(),
                ..baseline.clone()
            },
        ] {
            assert!(
                baseline.target_mismatches(&unknown).is_empty(),
                "an unknown value is no evidence of another target"
            );
            assert!(
                unknown.target_mismatches(&baseline).is_empty(),
                "on either side"
            );
            assert!(
                !baseline.timing_mismatches(&unknown).is_empty(),
                "while the comparison rules still fail closed"
            );
        }
    }

    #[test]
    fn describe_lists_every_mismatch() {
        let baseline = test_identity();
        let current = CaptureIdentity {
            cpu_brand: "Apple M1".to_owned(),
            logical_cores: 8,
            ..baseline.clone()
        };
        assert_eq!(
            describe_mismatches(&baseline.timing_mismatches(&current)),
            "cpu_brand: Apple M4 Pro -> Apple M1; logical_cores: 14 -> 8"
        );
    }

    #[test]
    fn detect_records_this_process() {
        let identity = CaptureIdentity::detect(
            "test",
            None,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        );
        assert_eq!(identity.os, std::env::consts::OS);
        assert_eq!(identity.arch, std::env::consts::ARCH);
        assert_eq!(identity.build_profile, "test");
        assert_eq!(
            identity.calibration_id,
            Metric::NotCaptured(NotCapturedReason::CalibrationIdUnset)
        );
        assert!(identity.logical_cores > 0);
        assert!(
            identity.git_sha.len() == 40 || identity.git_sha == UNKNOWN,
            "{}",
            identity.git_sha
        );
        // `--no-optional-locks` must not change what git reports. Compare
        // with git run without the flag wherever that works; the reference
        // sets `GIT_OPTIONAL_LOCKS=0` instead, so it takes no index lock in
        // a checkout that parallel sessions share.
        let reference = |args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .env("GIT_OPTIONAL_LOCKS", "0")
                .output()
                .ok()?;
            output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
        };
        if let Some(head) = reference(&["rev-parse", "HEAD"]) {
            assert_eq!(identity.git_sha, head.trim());
        }
        if let Some(status) = reference(&["status", "--porcelain", "--untracked-files=no"]) {
            assert_eq!(identity.git_dirty, !status.trim().is_empty());
        }
    }

    #[test]
    fn identity_rejects_unknown_fields() {
        let mut value = serde_json::to_value(test_identity()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("host".to_owned(), serde_json::json!("Darwin arm64"));
        assert!(serde_json::from_value::<CaptureIdentity>(value).is_err());
    }
}
