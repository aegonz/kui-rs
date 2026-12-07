//! Host time to `Instant` conversion (macOS uptime clock domain).
//!
//! All three macOS timing surfaces share one underlying monotonic uptime clock
//! (`mach_absolute_time` ticks, skipping system sleep):
//! - Display-link timestamps (`CADisplayLink`'s `timestamp` and
//!   `targetTimestamp` / `CACurrentMediaTime`) report host time in seconds.
//! - CoreAudio (`AudioTimeStamp.mHostTime`) and direct `mach_absolute_time()`
//!   reads report raw ticks, converted to host nanoseconds by [`ticks_to_ns`]
//!   with the timebase from [`mach_timebase`] (or [`mach_ticks_to_host_ns`]
//!   off realtime threads).
//! - Rust's `std::time::Instant` on macOS counts the same ticks behind an
//!   opaque representation, and [`crate::timings::stamp_ns`] measures
//!   nanoseconds since [`crate::timings::timing_epoch`] in that uptime domain.
//!
//! A [`HostClock`] pairs one `Instant` with one host-time reading (bracketed to
//! [`HostClock::MAX_BRACKET_NS`]) and converts in both directions via
//! [`HostClock::to_instant`] and [`HostClock::to_host_ns`]. The pair is
//! resampled every [`HostClock::RESAMPLE_AFTER`] to bound drift
//! (docs/perf/2026-09-v0-presented-time-spike.md, "Clock domain"; MT-D5 §2.5).
#![allow(unsafe_code)]

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use objc2_quartz_core_03::CACurrentMediaTime;

/// One `Instant` paired with one host-time reading (ns).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostClock {
    anchor: Instant,
    anchor_host_ns: u64,
}

impl HostClock {
    /// How long a sample stays fresh.
    pub const RESAMPLE_AFTER: Duration = Duration::from_secs(1);
    /// The widest bracket accepted without retrying (ns).
    pub const MAX_BRACKET_NS: u64 = 2_000;
    const ATTEMPTS: usize = 8;

    /// A clock from a known pair.
    pub const fn from_pair(anchor: Instant, anchor_host_ns: u64) -> Self {
        Self {
            anchor,
            anchor_host_ns,
        }
    }

    /// Sample the pair now.
    ///
    /// The `Instant` read is bracketed by two host-time reads and paired with
    /// their midpoint. Up to eight attempts are made, stopping at the first
    /// bracket of at most [`Self::MAX_BRACKET_NS`]; the narrowest one wins.
    pub fn sample() -> Self {
        Self::sample_with_bracket().0
    }

    /// Like [`Self::sample`], also returning the winning bracket width in ns.
    pub fn sample_with_bracket() -> (Self, u64) {
        let (mut best_width, mut best) = Self::bracketed();
        for _ in 1..Self::ATTEMPTS {
            if best_width <= Self::MAX_BRACKET_NS {
                break;
            }
            let (width, candidate) = Self::bracketed();
            if width < best_width {
                best_width = width;
                best = candidate;
            }
        }
        (best, best_width)
    }

    fn bracketed() -> (u64, Self) {
        let before = host_now_ns();
        let anchor = Instant::now();
        let after = host_now_ns();
        let width = after.saturating_sub(before);
        (width, Self::from_pair(anchor, before + width / 2))
    }

    /// The `Instant` of a host time given in ns.
    ///
    /// Takes `self` by value: `HostClock` is `Copy`, and clippy's
    /// `wrong_self_convention` wants `to_*` on a `Copy` type to do so.
    pub fn to_instant(self, host_ns: u64) -> Instant {
        if host_ns >= self.anchor_host_ns {
            self.anchor + Duration::from_nanos(host_ns - self.anchor_host_ns)
        } else {
            let back = Duration::from_nanos(self.anchor_host_ns - host_ns);
            self.anchor.checked_sub(back).unwrap_or(self.anchor)
        }
    }

    /// The host time (ns) of an `Instant`, the inverse of [`Self::to_instant`].
    ///
    /// Used by `kui-audio` at each output start to map
    /// [`crate::timings::timing_epoch`] into the `mach_absolute_time` host-ns
    /// domain (`epoch_host_ns = pair.to_host_ns(timing_epoch())`, MT-D5 §2.5).
    pub fn to_host_ns(self, instant: Instant) -> u64 {
        if instant >= self.anchor {
            let ahead = instant.saturating_duration_since(self.anchor);
            let ahead_ns = u64::try_from(ahead.as_nanos()).unwrap_or(u64::MAX);
            self.anchor_host_ns.saturating_add(ahead_ns)
        } else {
            let behind = self.anchor.saturating_duration_since(instant);
            let behind_ns = u64::try_from(behind.as_nanos()).unwrap_or(u64::MAX);
            self.anchor_host_ns.saturating_sub(behind_ns)
        }
    }

    /// Whether the pair is older than [`Self::RESAMPLE_AFTER`] at `now`.
    pub fn is_stale(self, now: Instant) -> bool {
        now.saturating_duration_since(self.anchor) >= Self::RESAMPLE_AFTER
    }

    /// Whether the pair is older than [`Self::RESAMPLE_AFTER`] at the host
    /// time `host_ns`.
    ///
    /// A link callback or a presented reading passes its own timestamp, so
    /// a caller that keeps the pair reads no clock to find that out.
    pub const fn is_stale_at_host_ns(self, host_ns: u64) -> bool {
        host_ns.saturating_sub(self.anchor_host_ns) >= Self::RESAMPLE_AFTER.as_nanos() as u64
    }
}

/// Host time now (ns), from `CACurrentMediaTime`.
pub fn host_now_ns() -> u64 {
    secs_to_host_ns(CACurrentMediaTime())
}

/// Host seconds to whole ns; non-positive or non-finite values give 0.
pub fn secs_to_host_ns(seconds: f64) -> u64 {
    if seconds.is_finite() && seconds > 0.0 {
        (seconds * 1e9).round() as u64
    } else {
        0
    }
}

/// Returns the cached `(numer, denom)` ratio from `mach_timebase_info`.
///
/// Realtime audio callbacks call this once at open and store `(numer, denom)`
/// so the callback converts ticks via the const [`ticks_to_ns`] without
/// touching `OnceLock` on the IO thread (MT-D5 §2.5).
pub fn mach_timebase() -> (u32, u32) {
    timebase()
}

/// `mach_absolute_time` ticks (e.g. CoreAudio `AudioTimeStamp.mHostTime`
/// for the `kui-audio` clock seam) to host ns in the `PresentTime` domain.
pub fn mach_ticks_to_host_ns(ticks: u64) -> u64 {
    let (numer, denom) = timebase();
    ticks_to_ns(ticks, numer, denom)
}

/// Ticks to ns for a `numer / denom` timebase; a zero `denom` means 1:1.
pub const fn ticks_to_ns(ticks: u64, numer: u32, denom: u32) -> u64 {
    if denom == 0 {
        return ticks;
    }
    ((ticks as u128 * numer as u128) / denom as u128) as u64
}

#[repr(C)]
#[derive(Default)]
struct MachTimebaseInfo {
    numer: u32,
    denom: u32,
}

unsafe extern "C" {
    fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
}

fn timebase() -> (u32, u32) {
    static TIMEBASE: OnceLock<(u32, u32)> = OnceLock::new();
    *TIMEBASE.get_or_init(|| {
        let mut info = MachTimebaseInfo::default();
        // SAFETY: mach_timebase_info only writes the two fields of `info`.
        let status = unsafe { mach_timebase_info(&raw mut info) };
        if status == 0 && info.denom != 0 {
            (info.numer, info.denom)
        } else {
            (1, 1)
        }
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn gap(a: Instant, b: Instant) -> Duration {
        if a > b { a - b } else { b - a }
    }

    #[test]
    fn a_later_host_time_maps_forward_by_the_difference() {
        let base = Instant::now();
        let clock = HostClock::from_pair(base, 1_000_000_000);
        assert_eq!(
            clock.to_instant(1_010_000_000),
            base + Duration::from_millis(10)
        );
    }

    #[test]
    fn an_earlier_host_time_maps_backward_by_the_difference() {
        let base = Instant::now() + Duration::from_secs(1);
        let clock = HostClock::from_pair(base, 1_000_000_000);
        assert_eq!(
            clock.to_instant(999_000_000),
            base - Duration::from_millis(1)
        );
    }

    #[test]
    fn seconds_convert_to_whole_nanoseconds_and_clamp_non_positive() {
        assert_eq!(secs_to_host_ns(1.5), 1_500_000_000);
        assert_eq!(secs_to_host_ns(0.6e-9), 1, "rounded, not truncated");
        assert_eq!(secs_to_host_ns(0.0), 0);
        assert_eq!(secs_to_host_ns(-3.0), 0);
        assert_eq!(secs_to_host_ns(f64::NAN), 0);
        assert_eq!(secs_to_host_ns(f64::INFINITY), 0);
    }

    #[test]
    fn ticks_scale_by_the_timebase() {
        assert_eq!(ticks_to_ns(24, 125, 3), 1_000);
        assert_eq!(ticks_to_ns(7, 1, 1), 7);
        assert_eq!(ticks_to_ns(7, 1, 0), 7);
    }

    /// A host time read between two instants maps between them, give or
    /// take 1 ms for the sample's own pairing. The test's reads are
    /// bracketed, so a test thread descheduled between them (a loaded
    /// machine) widens the bracket instead of failing the bound.
    #[test]
    fn a_sampled_clock_maps_host_now_to_instant_now() {
        let clock = HostClock::sample();
        let before = Instant::now();
        let host = host_now_ns();
        let after = Instant::now();
        let mapped = clock.to_instant(host);
        let slack = Duration::from_millis(1);
        assert!(
            mapped + slack > before && mapped < after + slack,
            "{:?} off a {:?} bracket",
            gap(mapped, before).max(gap(mapped, after)),
            after - before
        );
    }

    #[test]
    fn mach_ticks_and_media_time_share_one_domain() {
        unsafe extern "C" {
            fn mach_absolute_time() -> u64;
        }
        // SAFETY: mach_absolute_time has no preconditions.
        let from_ticks = mach_ticks_to_host_ns(unsafe { mach_absolute_time() });
        let from_media = host_now_ns();
        assert!(
            from_ticks.abs_diff(from_media) < 1_000_000,
            "{from_ticks} vs {from_media}"
        );
    }

    #[test]
    fn a_clock_goes_stale_after_the_resample_period() {
        let base = Instant::now();
        let clock = HostClock::from_pair(base, 0);
        assert!(!clock.is_stale(base + Duration::from_millis(999)));
        assert!(clock.is_stale(base + HostClock::RESAMPLE_AFTER));
    }

    #[test]
    fn a_clock_goes_stale_by_host_time_too() {
        let clock = HostClock::from_pair(Instant::now(), 5_000_000_000);
        assert!(!clock.is_stale_at_host_ns(5_999_999_999));
        assert!(clock.is_stale_at_host_ns(6_000_000_000));
        assert!(
            !clock.is_stale_at_host_ns(1),
            "a host time before the pair is not a stale pair"
        );
    }

    #[test]
    fn to_host_ns_inverts_to_instant_forward_and_backward() {
        let base = Instant::now() + Duration::from_secs(1);
        let clock = HostClock::from_pair(base, 5_000_000_000);
        let fwd = base + Duration::from_millis(25);
        let back = base - Duration::from_millis(12);
        assert_eq!(clock.to_host_ns(base), 5_000_000_000);
        assert_eq!(clock.to_host_ns(fwd), 5_025_000_000);
        assert_eq!(clock.to_host_ns(back), 4_988_000_000);
        assert_eq!(clock.to_instant(clock.to_host_ns(fwd)), fwd);
        assert_eq!(clock.to_instant(clock.to_host_ns(back)), back);

        let (numer, denom) = mach_timebase();
        assert!(numer > 0 && denom > 0);
        let (sampled, _width) = HostClock::sample_with_bracket();
        let now = Instant::now();
        let host_from_instant = sampled.to_host_ns(now);
        let host_now = host_now_ns();
        assert!(
            host_from_instant.abs_diff(host_now) < 5_000_000,
            "{host_from_instant} vs {host_now}"
        );
    }
}
