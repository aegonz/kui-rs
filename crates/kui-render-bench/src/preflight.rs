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
//! before and after it ([`gpu_util`]); the reading after a run includes
//! that run's own work.
//!
//! `KUI_RENDER_FORCE_PREFLIGHT=locked` or `=busy` fakes a refusal, for the
//! tests of that path.

use std::process::Command;
use std::time::Duration;

use serde::Serialize;

/// An idle GPU above this utilisation is busy.
pub const IDLE_MAX_PCT: u32 = 3;
/// Idle samples, [`SAMPLE_GAP`] apart.
pub const IDLE_SAMPLES: usize = 5;
pub const SAMPLE_GAP: Duration = Duration::from_secs(1);
/// Fakes a refusal: `locked` or `busy`.
pub const FORCE_PREFLIGHT: &str = "KUI_RENDER_FORCE_PREFLIGHT";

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
}
