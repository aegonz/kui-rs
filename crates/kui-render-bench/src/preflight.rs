//! The preflight: is the GPU quiet enough to time?
//!
//! A locked screen's animated wallpaper is a second GPU client: the S2-6
//! study read the GPU's device utilisation at 0-1 % idle and 14-16 % under
//! the wallpaper, which added about 2 ms to every p99. So before its runs
//! the bench reads whether the screen is locked and samples the GPU's
//! device utilisation (IOAccelerator `Device Utilization %`, through
//! `ioreg`) with nothing of its own running, and refuses (exit
//! [`crate::noadapter::EXIT_PREFLIGHT_REFUSED`]) a locked screen or an idle
//! GPU above [`IDLE_MAX_PCT`]. Every run also records the utilisation
//! before and after it ([`gpu_util`]). With `--gpu-util-during` it also
//! reads it during the run, every [`DURING_GAP`] on a thread of its own
//! ([`UtilSampler`]): an idle GPU before a run does not show a client that
//! wakes during it (F-71: a quiet machine's paced headless runs carried a
//! constant p99 tail the idle check did not see). Each reading spawns
//! `ioreg`, which walks the GPU driver's registry while frames are timed,
//! so it is opt-in, and the harness leaves every frame whose span overlaps
//! a reading out of the timing rows (and counts them). The readings during
//! and after a run include that run's own work.
//!
//! `KUI_RENDER_FORCE_PREFLIGHT=locked` or `=busy` fakes a refusal, for the
//! tests of that path.

use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;

/// An idle GPU above this utilisation is busy.
pub const IDLE_MAX_PCT: u32 = 3;
/// Idle samples, [`SAMPLE_GAP`] apart.
pub const IDLE_SAMPLES: usize = 5;
pub const SAMPLE_GAP: Duration = Duration::from_secs(1);
/// Fakes a refusal: `locked` or `busy`.
pub const FORCE_PREFLIGHT: &str = "KUI_RENDER_FORCE_PREFLIGHT";
/// The gap between readings during a run.
pub const DURING_GAP: Duration = Duration::from_secs(1);

/// What the preflight saw.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Preflight {
    /// `check` (refuses) or `record` (only records).
    pub mode: &'static str,
    /// `None` when it could not be read.
    pub screen_locked: Option<bool>,
    /// The idle samples that could be read, in percent.
    pub idle_gpu_util_pct: Vec<u32>,
    /// Why the GPU is not quiet, when it is not.
    pub objection: Option<String>,
}

/// The GPU's device utilisation now, in percent; `None` when unreadable.
pub fn gpu_util() -> Option<u32> {
    let out = Command::new("/usr/sbin/ioreg")
        .args(["-r", "-d", "1", "-w", "0", "-c", "IOAccelerator"])
        .output()
        .ok()?;
    parse_gpu_util(&String::from_utf8_lossy(&out.stdout))
}

/// The first `"Device Utilization %"=N` in `ioreg` output.
pub fn parse_gpu_util(text: &str) -> Option<u32> {
    const KEY: &str = "\"Device Utilization %\"=";
    let rest = &text[text.find(KEY)? + KEY.len()..];
    let digits = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..digits].parse().ok()
}

/// One reading during a run: when its `ioreg` ran, and what it read.
#[derive(Clone, Copy, Debug)]
pub struct UtilSample {
    pub start: Instant,
    pub end: Instant,
    /// In percent; `None` when unreadable.
    pub pct: Option<u32>,
}

/// Reads the GPU's device utilisation every `gap` on a thread of its own.
///
/// The thread runs at utility QoS until [`Self::stop`]. Its `ioreg` runs
/// and its allocations stay on it, so the frame thread's counts do not see
/// them.
pub struct UtilSampler {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<Vec<UtilSample>>>,
}

impl UtilSampler {
    /// Start sampling; the first reading is one `gap` from now.
    pub fn start(gap: Duration) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new()
            .name("kui-render-bench gpu util".to_owned())
            .spawn(move || {
                crate::harness::utility();
                let mut seen = Vec::new();
                loop {
                    let next = Instant::now() + gap;
                    while !stopped.load(Ordering::Acquire) && Instant::now() < next {
                        std::thread::park_timeout(next.saturating_duration_since(Instant::now()));
                    }
                    if stopped.load(Ordering::Acquire) {
                        return seen;
                    }
                    let start = Instant::now();
                    let pct = gpu_util();
                    seen.push(UtilSample {
                        start,
                        end: Instant::now(),
                        pct,
                    });
                }
            })
            .ok();
        Self { stop, thread }
    }

    /// Ask the thread to stop without waiting for it: a reading in flight
    /// finishes on its own.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    /// Stop, wait for the thread, and every reading (none when the thread
    /// could not start).
    pub fn finish(self) -> Vec<UtilSample> {
        self.stop();
        self.thread
            .map_or_else(Vec::new, |thread| thread.join().unwrap_or_default())
    }
}

/// Whether the login session's screen is locked; `None` when unreadable.
pub fn screen_locked() -> Option<bool> {
    let out = Command::new("/usr/sbin/ioreg")
        .args(["-n", "Root", "-d", "1", "-a"])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| parse_screen_locked(&String::from_utf8_lossy(&out.stdout)))
}

/// `CGSSessionScreenIsLocked` in the root's property list: absent or false
/// is unlocked.
pub fn parse_screen_locked(plist: &str) -> bool {
    const KEY: &str = "<key>CGSSessionScreenIsLocked</key>";
    plist
        .find(KEY)
        .is_some_and(|at| plist[at + KEY.len()..].trim_start().starts_with("<true/>"))
}

/// Why `seen` must not be timed, if it must not.
pub fn verdict(seen: &Preflight) -> Option<String> {
    if seen.screen_locked == Some(true) {
        return Some("the screen is locked (its wallpaper is a second GPU client)".to_owned());
    }
    let max = seen.idle_gpu_util_pct.iter().copied().max()?;
    (max > IDLE_MAX_PCT).then(|| format!("the idle GPU is busy: {max} % > {IDLE_MAX_PCT} %"))
}

/// Read the screen and sample the idle GPU, and say what stands against
/// timing it.
pub fn check(mode: &'static str) -> Preflight {
    let mut seen = match std::env::var(FORCE_PREFLIGHT).as_deref() {
        Ok("locked") => Preflight {
            screen_locked: Some(true),
            ..Preflight::default()
        },
        Ok("busy") => Preflight {
            screen_locked: Some(false),
            idle_gpu_util_pct: vec![40],
            ..Preflight::default()
        },
        _ => {
            let screen_locked = screen_locked();
            let mut idle = Vec::with_capacity(IDLE_SAMPLES);
            for i in 0..IDLE_SAMPLES {
                if i > 0 {
                    std::thread::sleep(SAMPLE_GAP);
                }
                idle.extend(gpu_util());
            }
            Preflight {
                screen_locked,
                idle_gpu_util_pct: idle,
                ..Preflight::default()
            }
        }
    };
    seen.mode = mode;
    seen.objection = verdict(&seen);
    seen
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings_parse_and_refuse() {
        let ioreg = r#"| "PerformanceStatistics" = {"Tiler Utilization %"=0,"Device Utilization %"=14,"Renderer Utilization %"=9}"#;
        assert_eq!(parse_gpu_util(ioreg), Some(14));
        assert_eq!(parse_gpu_util("no key here"), None);
        let locked = "<dict>\n\t<key>CGSSessionScreenIsLocked</key>\n\t<true/>\n</dict>";
        assert!(parse_screen_locked(locked));
        assert!(!parse_screen_locked(&locked.replace("<true/>", "<false/>")));
        assert!(!parse_screen_locked("<dict></dict>"));
        let quiet = Preflight {
            screen_locked: Some(false),
            idle_gpu_util_pct: vec![0, 1, 3],
            ..Preflight::default()
        };
        assert_eq!(verdict(&quiet), None);
        let busy = Preflight {
            idle_gpu_util_pct: vec![0, 4],
            ..quiet.clone()
        };
        assert!(verdict(&busy).is_some_and(|why| why.contains("4 %")));
        let locked = Preflight {
            screen_locked: Some(true),
            ..quiet
        };
        assert!(verdict(&locked).is_some_and(|why| why.contains("locked")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_mac_reports_its_gpu_and_its_screen() {
        assert!(gpu_util().is_some_and(|pct| pct <= 100));
        assert!(screen_locked().is_some());
    }

    /// Run the sampler for 1 s, then stop it: its readings, and how long the
    /// stop took. Every reading it took is a valid one.
    #[cfg(target_os = "macos")]
    fn sample_for_a_second() -> (Vec<UtilSample>, Duration) {
        let sampler = UtilSampler::start(Duration::from_millis(150));
        std::thread::sleep(Duration::from_secs(1));
        let started = Instant::now();
        let seen = sampler.finish();
        let stopping = started.elapsed();
        assert!(
            seen.iter()
                .all(|s| s.start <= s.end && s.pct.is_some_and(|pct| pct <= 100)),
            "{seen:?}"
        );
        (seen, stopping)
    }

    /// The sampler stops when told, and every reading it took is valid.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_sampler_stops_when_told_with_valid_readings() {
        sample_for_a_second();
    }

    /// The sampler reads during the run and stops promptly. Its thread is a
    /// utility-QoS thread that shells out for each reading, so other builds
    /// on the machine can hold both bounds off: the floor skips it. Run it
    /// in a quiet window: `cargo test --locked -p kui-render-bench --lib --
    /// --ignored --exact
    /// preflight::tests::the_sampler_reads_during_and_stops_promptly`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "wall-clock: run quiet"]
    fn the_sampler_reads_during_and_stops_promptly() {
        let (seen, stopping) = sample_for_a_second();
        assert!(stopping < Duration::from_secs(1), "it stops promptly");
        assert!(seen.len() >= 2, "{seen:?}");
    }
}
