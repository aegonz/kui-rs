//! The display's native rate and the display-link rate request
//! (the native-rate contract, ADR-047 as amended on 2026-09-25).
//!
//! Pure and platform-independent. The macOS view link
//! (`vsync::macos::view_link`) reads a [`ScreenRates`] from `NSScreen` on
//! the main thread, follows the display's maximum through a
//! [`RateFollower`], and turns each [`RateRequest`] into a
//! `CAFrameRateRange`. Core Animation treats the range as a hint, so the
//! FrameScheduler's one frame per slot stays the enforcement.

use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::Duration;

/// Lowest native rate KUI accepts from a display report, in Hz.
pub const MIN_NATIVE_HZ: u16 = 1;

/// Highest native rate KUI accepts from a display report, in Hz: 400, the
/// rate of `vsync::MIN_PERIOD` (2.5 ms).
pub const MAX_NATIVE_HZ: u16 = 400;

/// The precision of a native-period reading, as a divisor of T: T/1024.
///
/// Readings of one display mode (`CADisplayLink.duration`, NSScreen's
/// `minimumRefreshInterval`, CoreVideo's nominal period) can differ at the
/// ppm level, and link stamps sit on the 24 MHz host-time grid (41.67 ns).
/// T/1024 (8.1 µs at 120 Hz, 4.1 µs at 240 Hz) bounds both, and stays below
/// the 0.1% step between a whole-Hz mode and its NTSC neighbour (60 and
/// 59.94 Hz). [`RateFollower`] holds its period within it from one
/// `duration` to the next, and consumers that snap to T or compare native
/// periods use the same bound. A `u128`, the type of `Duration::as_nanos`.
///
/// It bounds the wobble of one reading, not the gap between two kinds of
/// reading: that gap is steady, so inside the bound it would be a lasting
/// error in T. A measured 75 Hz mode's whole-Hz period is 4,875 ns under its
/// `duration`, and T/1024 there is 13,025 ns. So [`RateFollower`] never
/// measures a `duration` against the period seeded from the screen.
pub const NATIVE_PERIOD_PRECISION_DIVISOR: u128 = 1024;

/// What `NSScreen` reports about a display's refresh (NSScreen.h:105-120,
/// macOS 12+), in AppKit's units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenRates {
    /// `maximumFramesPerSecond`; 0 before macOS 12.
    pub maximum_frames_per_second: isize,
    /// `minimumRefreshInterval` in seconds: "the shortest amount of time a
    /// frame will be present on screen".
    pub minimum_refresh_interval_s: f64,
    /// `maximumRefreshInterval` in seconds. It equals the minimum on a
    /// display without variable refresh (NSScreen.h:112, :118).
    pub maximum_refresh_interval_s: f64,
}

impl ScreenRates {
    /// The display's maximum rate in Hz: `maximumFramesPerSecond`, else the
    /// rate its minimum refresh interval implies.
    pub fn native_hz(self) -> Option<u16> {
        native_hz_from_screen(self.maximum_frames_per_second)
            .or_else(|| native_hz_from_duration(self.minimum_refresh_interval_s))
    }

    /// The native period T: `minimumRefreshInterval` when it is usable (it
    /// keeps a fractional rate such as 59.94 Hz exact), else
    /// 1/`maximumFramesPerSecond`.
    pub fn native_period(self) -> Option<Duration> {
        period_from_secs(self.minimum_refresh_interval_s)
            .or_else(|| native_hz_from_screen(self.maximum_frames_per_second).map(period_of_hz))
    }

    /// Whether the display refreshes at a variable rate: its maximum refresh
    /// interval is longer than its minimum (ProMotion: 8.33 ms to 41.67 ms).
    /// A fixed-refresh display of any rate reports the two as equal.
    pub fn is_variable_refresh(self) -> bool {
        let (shortest, longest) = (
            self.minimum_refresh_interval_s,
            self.maximum_refresh_interval_s,
        );
        shortest.is_finite() && longest.is_finite() && shortest > 0.0 && longest > shortest * 1.001
    }
}

/// The period of `hz`, rounded to the nearest nanosecond.
pub fn period_of_hz(hz: u16) -> Duration {
    let hz = u64::from(hz.max(1));
    Duration::from_nanos((1_000_000_000 + hz / 2) / hz)
}

/// `seconds` as an exact period, when it is one a display could have:
/// 1/[`MAX_NATIVE_HZ`] (2.5 ms) to 1/[`MIN_NATIVE_HZ`] (1 s).
pub(crate) fn period_from_secs(seconds: f64) -> Option<Duration> {
    let (shortest, longest) = (
        1.0 / f64::from(MAX_NATIVE_HZ),
        1.0 / f64::from(MIN_NATIVE_HZ),
    );
    (seconds.is_finite() && (shortest..=longest).contains(&seconds))
        .then(|| Duration::from_secs_f64(seconds))
}

/// The display's maximum rate from `CADisplayLink.duration`, in seconds.
///
/// `duration` is the duration of a display frame (CADisplayLink.h:54-60),
/// which stays at the maximum's frame time whatever rate the link runs at
/// (measured: 8.333 ms with a link at 30 Hz on the 120 Hz panel). It is
/// undefined before the first callback, so a link seeds its follower from
/// the screen.
pub fn native_hz_from_duration(duration_s: f64) -> Option<u16> {
    if !(duration_s.is_finite() && duration_s > 0.0) {
        return None;
    }
    let hz = (1.0 / duration_s).round();
    // In range and integral after `round`, so the cast is exact.
    (f64::from(MIN_NATIVE_HZ)..=f64::from(MAX_NATIVE_HZ))
        .contains(&hz)
        .then_some(hz as u16)
}

/// The display's maximum rate from `NSScreen.maximumFramesPerSecond`
/// (0 before macOS 12, which maps to `None`).
pub fn native_hz_from_screen(maximum_frames_per_second: isize) -> Option<u16> {
    u16::try_from(maximum_frames_per_second)
        .ok()
        .filter(|hz| (MIN_NATIVE_HZ..=MAX_NATIVE_HZ).contains(hz))
}

/// A display-link rate request in Hz: field for field a `CAFrameRateRange`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateRequest {
    /// Lowest acceptable rate.
    pub minimum: f32,
    /// Highest acceptable rate.
    pub maximum: f32,
    /// Preferred rate; 0 lets the system choose inside the range.
    pub preferred: f32,
}

impl RateRequest {
    /// `CAFrameRateRangeDefault` (all zero). Apple's documentation calls it
    /// the display's maximum refresh rate; the header does not say so.
    pub const DEFAULT: Self = Self {
        minimum: 0.0,
        maximum: 0.0,
        preferred: 0.0,
    };

    /// The native request: the fixed range (F, F, F) at the display's
    /// maximum F, or [`Self::DEFAULT`] while F is unknown.
    ///
    /// It is fixed, not (120, F, F): a range whose minimum and maximum
    /// differ lets Core Animation adjust the rate "to better align with
    /// other animation sources" (CADisplayLink.h:94-101), which could hold a
    /// 240 Hz display at 120 Hz.
    pub fn native(native_hz: Option<u16>) -> Self {
        native_hz.map_or(Self::DEFAULT, |hz| {
            let hz = f32::from(hz);
            Self {
                minimum: hz,
                maximum: hz,
                preferred: hz,
            }
        })
    }

    /// Whether Core Animation accepts this range. Any other range throws
    /// `NSInvalidArgumentException` ("invalid range") from
    /// `setPreferredFrameRateRange:`, which must never reach Rust.
    ///
    /// The rule measured on macOS 27 (Mac16,8, ProMotion panel): all zero is
    /// accepted; otherwise `0 < minimum <= maximum`, and `preferred` is 0 or
    /// inside `[minimum, maximum]`. Non-finite values are refused here,
    /// because nothing documents them.
    pub fn is_valid(self) -> bool {
        let finite =
            self.minimum.is_finite() && self.maximum.is_finite() && self.preferred.is_finite();
        if !finite {
            return false;
        }
        if self == Self::DEFAULT {
            return true;
        }
        self.minimum > 0.0
            && self.minimum <= self.maximum
            && (self.preferred == 0.0 || (self.minimum..=self.maximum).contains(&self.preferred))
    }
}

/// The native rate and period a display link follows.
///
/// They are seeded from the screen when the link is created, then
/// re-derived from every tick's `duration`, so the request follows the
/// window to another display.
///
/// The period T is exact, and only the rate is whole Hz. A 59.94 Hz mode
/// keeps T = 16,683,333 ns, where its whole-Hz 60 would give 16,666,667 ns,
/// 0.1% short, and requests (60, 60, 60), which the system clamps to the
/// mode.
///
/// The screen's period is only a seed. The first usable `duration` always
/// replaces it, however close the two are: a measured 75 Hz display's mode
/// says 13,333,333 ns where its `duration` is 13,338,208 ns, inside T/1024,
/// and a T held at the mode's value would drift one native slot every
/// 2,736 frames. From then on T is held steady between readings: a
/// `duration` within T/1024 ([`NATIVE_PERIOD_PRECISION_DIVISOR`]) of the
/// held one leaves it bit-identical, so it changes only with the display or
/// its mode.
///
/// A link's owner (which applies [`Self::request`] when the link starts)
/// and its tick target (which calls [`Self::observe_duration`] and reads
/// [`Self::native_period`]) share it. The tick target is its only writer.
/// Its state is two atomics and the screen's period, fixed at creation: no
/// lock and no allocation.
#[derive(Debug, Default)]
pub struct RateFollower {
    /// The display's maximum in whole Hz; 0 while unknown.
    native_hz: AtomicU16,
    /// The held `duration`, as an exact frame time in ns: the first usable
    /// reading, then each reading more than T/1024 from the one held before
    /// it. 0 until the first. It is at most 1 s, so it fits.
    observed_period_ns: AtomicU32,
    /// The exact period of the screen the follower was created from
    /// ([`ScreenRates::native_period`], `minimumRefreshInterval`): the seed
    /// that [`Self::native_period`] reports until a `duration` is held. No
    /// reading is ever measured against it.
    screen_period: Option<Duration>,
}

impl RateFollower {
    /// A follower seeded from the window's screen, if known.
    pub fn new(screen: Option<ScreenRates>) -> Self {
        Self {
            native_hz: AtomicU16::new(screen.and_then(ScreenRates::native_hz).unwrap_or(0)),
            observed_period_ns: AtomicU32::new(0),
            screen_period: screen.and_then(ScreenRates::native_period),
        }
    }

    /// The display's maximum in whole Hz, if known. The request uses it.
    pub fn native_hz(&self) -> Option<u16> {
        match self.native_hz.load(Ordering::Relaxed) {
            0 => None,
            hz => Some(hz),
        }
    }

    /// The display's exact native period T, if known.
    ///
    /// The tick `duration` held by [`Self::observe_duration`], else the
    /// period of the screen the follower was created from, else
    /// 1/[`Self::native_hz`].
    pub fn native_period(&self) -> Option<Duration> {
        match self.observed_period_ns.load(Ordering::Relaxed) {
            0 => self
                .screen_period
                .or_else(|| self.native_hz().map(period_of_hz)),
            nanos => Some(Duration::from_nanos(u64::from(nanos))),
        }
    }

    /// The range to request while the window has demand.
    pub fn request(&self) -> RateRequest {
        RateRequest::native(self.native_hz())
    }

    /// Record the exact period and the whole-Hz maximum that a tick's
    /// `duration` implies.
    ///
    /// The first usable `duration` is always held. It replaces the period
    /// seeded from the screen however close the two are, because the
    /// screen's value can sit within T/1024 of the link's frame time
    /// without being equal to it.
    ///
    /// After that the period is held within
    /// [`NATIVE_PERIOD_PRECISION_DIVISOR`], between `duration` readings
    /// only. A reading at most T/1024 from the held `duration` leaves T
    /// bit-identical, so readers that compare native periods for equality
    /// see a change only with the display or its mode. A reading further
    /// away replaces it: 60 to 59.94 Hz moves T by 16,666 ns, past
    /// T/1024 = 16,276 ns.
    ///
    /// Returns the request to re-apply when the whole-Hz maximum changed
    /// (the window moved to another display, or the OS changed the display's
    /// maximum), and `None` otherwise, including for a `duration` that is
    /// undefined or outside 2.5 ms to 1 s, which changes nothing.
    pub fn observe_duration(&self, duration_s: f64) -> Option<RateRequest> {
        let period = period_from_secs(duration_s)?;
        let seen = native_hz_from_duration(duration_s)?;
        // The held `duration`, never the screen's seed: 0 means that no
        // reading is held yet, and the first one is stored whatever it is.
        let held = u128::from(self.observed_period_ns.load(Ordering::Relaxed));
        let moved =
            held == 0 || period.as_nanos().abs_diff(held) > held / NATIVE_PERIOD_PRECISION_DIVISOR;
        if moved {
            // `period_from_secs` bounds it to 1 s, so the nanoseconds fit.
            let nanos = u32::try_from(period.as_nanos()).ok()?;
            self.observed_period_ns.store(nanos, Ordering::Relaxed);
        }
        // The tick target is the only writer, so a load and a store on a
        // change are enough, and a steady display's ticks write nothing.
        if self.native_hz.load(Ordering::Relaxed) == seen {
            return None;
        }
        self.native_hz.store(seen, Ordering::Relaxed);
        Some(RateRequest::native(Some(seen)))
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// The ProMotion panel as `NSScreen` reports it (measured on the
    /// owner's Mac16,8, macOS 27): 120 Hz, variable down to 24 Hz.
    const PROMOTION: ScreenRates = ScreenRates {
        maximum_frames_per_second: 120,
        minimum_refresh_interval_s: 0.008_333_291,
        maximum_refresh_interval_s: 0.041_666_667,
    };

    /// A 59.94 Hz mode (60000/1001 Hz, a 1001/60000 s frame): the integer
    /// `maximumFramesPerSecond` says 60, and `minimumRefreshInterval` keeps
    /// the exact frame.
    const NTSC: ScreenRates = ScreenRates {
        maximum_frames_per_second: 60,
        minimum_refresh_interval_s: 1001.0 / 60_000.0,
        maximum_refresh_interval_s: 1001.0 / 60_000.0,
    };

    /// Assert that `period` is `nanos` ns, within the 1 ns that the float
    /// conversion may round.
    fn assert_period_ns(period: Option<Duration>, nanos: u128) {
        let period = period.expect("a period");
        assert!(
            period.as_nanos().abs_diff(nanos) <= 1,
            "{period:?} vs {nanos} ns"
        );
    }

    /// A fake fixed-refresh screen at `hz`.
    fn fixed(hz: isize) -> ScreenRates {
        let interval = 1.0 / hz as f64;
        ScreenRates {
            maximum_frames_per_second: hz,
            minimum_refresh_interval_s: interval,
            maximum_refresh_interval_s: interval,
        }
    }

    fn range(minimum: f32, maximum: f32, preferred: f32) -> RateRequest {
        RateRequest {
            minimum,
            maximum,
            preferred,
        }
    }

    #[test]
    fn fake_screens_report_their_native_rate_and_period() {
        for (screen, hz) in [
            (fixed(60), 60),
            (PROMOTION, 120),
            (fixed(144), 144),
            (fixed(165), 165),
            (fixed(240), 240),
        ] {
            assert_eq!(screen.native_hz(), Some(hz), "{screen:?}");
            let period = screen.native_period().expect("a period");
            let want = period_of_hz(hz);
            assert!(
                period.abs_diff(want) < Duration::from_micros(1),
                "{screen:?}: {period:?} vs {want:?}"
            );
        }
    }

    #[test]
    fn a_fractional_rate_keeps_its_exact_period() {
        // 59.94 Hz (1001/60000 s): `minimumRefreshInterval` keeps it, where
        // the integer `maximumFramesPerSecond` says 60.
        assert_eq!(NTSC.native_hz(), Some(60));
        assert_eq!(
            NTSC.native_period(),
            Some(Duration::from_secs_f64(1001.0 / 60_000.0))
        );
    }

    #[test]
    fn a_screen_before_macos_12_reports_nothing() {
        let old = ScreenRates {
            maximum_frames_per_second: 0,
            minimum_refresh_interval_s: 0.0,
            maximum_refresh_interval_s: 0.0,
        };
        assert_eq!(old.native_hz(), None);
        assert_eq!(old.native_period(), None);
        assert!(!old.is_variable_refresh());
    }

    #[test]
    fn only_a_screen_with_a_refresh_range_is_variable_refresh() {
        assert!(PROMOTION.is_variable_refresh());
        for hz in [60, 144, 165, 240] {
            assert!(!fixed(hz).is_variable_refresh(), "{hz} Hz");
        }
    }

    #[test]
    fn the_native_request_is_the_fixed_range_at_the_display_maximum() {
        for hz in [60_u16, 120, 144, 165, 240] {
            let f = f32::from(hz);
            assert_eq!(RateRequest::native(Some(hz)), range(f, f, f));
        }
        assert_eq!(RateRequest::native(None), RateRequest::DEFAULT);
    }

    #[test]
    fn validity_matches_the_measured_core_animation_rule() {
        assert!(RateRequest::DEFAULT.is_valid());
        assert!(range(120.0, 120.0, 120.0).is_valid());
        assert!(range(1.0, 120.0, 0.0).is_valid());
        assert!(range(60.0, 240.0, 240.0).is_valid());
        assert!(!range(0.0, 120.0, 0.0).is_valid(), "threw on macOS 27");
        assert!(!range(30.0, 60.0, 90.0).is_valid(), "threw on macOS 27");
        assert!(!range(60.0, 30.0, 30.0).is_valid(), "threw on macOS 27");
        assert!(!range(f32::NAN, 120.0, 120.0).is_valid());
        assert!(!range(120.0, f32::INFINITY, f32::INFINITY).is_valid());
    }

    #[test]
    fn every_native_request_is_valid() {
        assert!(RateRequest::native(None).is_valid());
        for hz in MIN_NATIVE_HZ..=MAX_NATIVE_HZ {
            assert!(RateRequest::native(Some(hz)).is_valid(), "{hz} Hz");
        }
    }

    #[test]
    fn a_link_on_a_fake_screen_starts_at_its_maximum() {
        for (screen, hz) in [
            (fixed(60), 60.0),
            (PROMOTION, 120.0),
            (fixed(144), 144.0),
            (fixed(240), 240.0),
        ] {
            let follower = RateFollower::new(Some(screen));
            assert_eq!(follower.request(), range(hz, hz, hz), "{screen:?}");
        }
    }

    #[test]
    fn moving_to_a_faster_display_re_requests_its_maximum() {
        let follower = RateFollower::new(Some(PROMOTION));
        // Ticks on the panel: `duration` gives the seed's whole-Hz rate, so
        // nothing is re-requested.
        assert_eq!(follower.observe_duration(1.0 / 120.0), None);
        // The window lands on a 240 Hz display. The next tick's `duration`
        // is 4.167 ms, and the link re-requests (240, 240, 240).
        assert_eq!(
            follower.observe_duration(1.0 / 240.0),
            Some(RateRequest::native(Some(240)))
        );
        assert_eq!(follower.native_period(), Some(period_of_hz(240)));
        assert_eq!(
            follower.observe_duration(1.0 / 240.0),
            None,
            "once per change"
        );
        // And back to a 60 Hz display.
        assert_eq!(
            follower.observe_duration(1.0 / 60.0),
            Some(RateRequest::native(Some(60)))
        );
    }

    #[test]
    fn an_undefined_duration_keeps_the_seed() {
        let follower = RateFollower::new(Some(fixed(144)));
        for duration in [0.0, -1.0, f64::NAN, f64::INFINITY, 1e-6] {
            assert_eq!(follower.observe_duration(duration), None, "{duration}");
        }
        assert_eq!(follower.native_hz(), Some(144));
        assert_eq!(follower.native_period(), fixed(144).native_period());
    }

    #[test]
    fn an_unknown_seed_learns_the_rate_from_the_first_tick() {
        let follower = RateFollower::new(None);
        assert_eq!(follower.request(), RateRequest::DEFAULT);
        assert_eq!(follower.native_period(), None);
        assert_eq!(
            follower.observe_duration(1.0 / 165.0),
            Some(RateRequest::native(Some(165)))
        );
    }

    #[test]
    fn a_fractional_mode_keeps_its_exact_period_and_requests_the_whole_rate() {
        // The 59.94 and 119.88 Hz modes (60000/1001 and 120000/1001 Hz). T
        // is the exact frame time; only the request is whole Hz, 60 and 120,
        // which the system clamps to the mode.
        for (duration, nanos, hz) in [
            (1001.0 / 60_000.0, 16_683_333, 60_u16),
            (1001.0 / 120_000.0, 8_341_667, 120),
        ] {
            // An unknown seed: the first tick brings the rate and T.
            let learned = RateFollower::new(None);
            assert_eq!(
                learned.observe_duration(duration),
                Some(RateRequest::native(Some(hz)))
            );
            assert_eq!(learned.native_hz(), Some(hz));
            assert_period_ns(learned.native_period(), nanos);
            // Seeded at the whole rate: the tick refreshes T, and the
            // unchanged rate is not re-requested.
            let seeded = RateFollower::new(Some(fixed(hz as isize)));
            assert_eq!(seeded.observe_duration(duration), None, "{hz} Hz");
            assert_eq!(seeded.request(), RateRequest::native(Some(hz)));
            assert_period_ns(seeded.native_period(), nanos);
        }
    }

    #[test]
    fn before_its_first_tick_a_follower_on_a_59_94_hz_screen_has_the_exact_period() {
        // No `duration` yet: T is the screen's `minimumRefreshInterval`, not
        // the 16,666,667 ns of its whole-Hz `maximumFramesPerSecond`.
        let follower = RateFollower::new(Some(NTSC));
        assert_eq!(follower.native_hz(), Some(60));
        assert_eq!(follower.request(), RateRequest::native(Some(60)));
        assert_period_ns(follower.native_period(), 16_683_333);
    }

    #[test]
    fn the_first_duration_replaces_a_whole_hz_screen_seed_within_the_bound() {
        // The owner's 75 Hz external display (spike of 2026-10-09). The mode
        // says 75.000 Hz, 13,333,333 ns, and `duration` is 13,338,208.3 ns
        // (74.973 Hz). They are 4,875 ns apart, inside T/1024 (13,025 ns),
        // and the first reading still replaces the seed: held, the seed
        // would be 0.037% short, one native slot of drift every 2,736
        // frames (36 s).
        let follower = RateFollower::new(Some(fixed(75)));
        assert_period_ns(follower.native_period(), 13_333_333);
        // The whole-Hz maximum is unchanged, so nothing is re-requested.
        assert_eq!(follower.observe_duration(0.013_338_208_3), None);
        assert_period_ns(follower.native_period(), 13_338_208);
        assert_eq!(follower.native_hz(), Some(75));
        assert_eq!(follower.request(), RateRequest::native(Some(75)));
    }

    #[test]
    fn the_first_duration_replaces_the_promotion_panel_seed() {
        // The internal panel: `NSScreen` reports 8,333,291 ns, and
        // `duration` is 8,333,333.3 ns (spike of 2026-10-09). They are 42 ns
        // apart, far inside T/1024 (8,137 ns). Held, the seed would drift
        // one native slot in about 198,000 frames (27 minutes).
        let follower = RateFollower::new(Some(PROMOTION));
        assert_period_ns(follower.native_period(), 8_333_291);
        assert_eq!(follower.observe_duration(0.008_333_333_3), None);
        assert_period_ns(follower.native_period(), 8_333_333);
        assert_eq!(follower.native_hz(), Some(120));
    }

    #[test]
    fn a_wobbling_duration_keeps_the_period_bit_identical() {
        // 1,000 readings within ±50 ns of 8,333,333 ns, far inside T/1024
        // (8,137 ns): T stays the first reading, bit for bit, so a reader
        // that compares native periods for equality sees no change.
        let follower = RateFollower::new(None);
        assert_eq!(
            follower.observe_duration(1.0 / 120.0),
            Some(RateRequest::native(Some(120)))
        );
        let held = follower.native_period();
        assert_period_ns(held, 8_333_333);
        for tick in 0..1_000_u64 {
            let wobbled = Duration::from_nanos(8_333_283 + tick * 37 % 101);
            assert_eq!(
                follower.observe_duration(wobbled.as_secs_f64()),
                None,
                "tick {tick}"
            );
            assert_eq!(follower.native_period(), held, "tick {tick}: {wobbled:?}");
        }
    }

    #[test]
    fn after_the_first_duration_the_hold_is_measured_from_it_not_from_the_seed() {
        // The 75 Hz display again. Once the first `duration` is held, the
        // bound is measured from it, and the seed plays no further part.
        let follower = RateFollower::new(Some(fixed(75)));
        assert_eq!(follower.observe_duration(0.013_338_208_3), None);
        let held = follower.native_period();
        assert_period_ns(held, 13_338_208);
        // Each reading is within T/1024 (13,025 ns) of the held one, so T
        // stays bit-identical: 50 ns either side, the seed's own
        // 13,333,333 ns (4,875 ns below), and 10,000 ns above, which is
        // 14,875 ns from the seed and so past a bound measured from it.
        for nanos in [13_338_158, 13_338_258, 13_333_333, 13_348_208] {
            let reading = Duration::from_nanos(nanos);
            assert_eq!(
                follower.observe_duration(reading.as_secs_f64()),
                None,
                "{nanos} ns"
            );
            assert_eq!(follower.native_period(), held, "{nanos} ns");
        }
    }

    #[test]
    fn a_step_past_the_precision_bound_replaces_the_period() {
        // 120 to 119.88 Hz: 8,341,667 ns is 8,334 ns from 8,333,333 ns, past
        // T/1024 (8,137 ns). 60 to 59.94 Hz: 16,683,333 ns is 16,666 ns from
        // 16,666,667 ns, past T/1024 (16,276 ns). The whole-Hz rate is
        // unchanged, so neither step re-requests.
        for (whole, fractional, nanos) in [
            (1.0 / 120.0, 1001.0 / 120_000.0, 8_341_667),
            (1.0 / 60.0, 1001.0 / 60_000.0, 16_683_333),
        ] {
            let follower = RateFollower::new(None);
            assert!(follower.observe_duration(whole).is_some(), "{nanos} ns");
            assert_eq!(follower.observe_duration(fractional), None, "{nanos} ns");
            assert_period_ns(follower.native_period(), nanos);
        }
    }

    #[test]
    fn native_rates_come_from_duration_or_screen() {
        assert_eq!(native_hz_from_duration(1.0 / 120.0), Some(120));
        assert_eq!(native_hz_from_duration(0.008_333_360_5), Some(120));
        assert_eq!(native_hz_from_duration(1001.0 / 60_000.0), Some(60));
        assert_eq!(native_hz_from_duration(1.0 / 240.0), Some(240));
        assert_eq!(native_hz_from_duration(0.0), None);
        assert_eq!(native_hz_from_duration(1e-6), None);
        assert_eq!(native_hz_from_screen(144), Some(144));
        assert_eq!(native_hz_from_screen(0), None);
        assert_eq!(native_hz_from_screen(-1), None);
        assert_eq!(native_hz_from_screen(100_000), None);
        assert_eq!(native_hz_from_screen(400), Some(MAX_NATIVE_HZ));
        assert_eq!(native_hz_from_screen(401), None);
        assert_eq!(native_hz_from_duration(1.0 / 500.0), None);
        // The ceiling and the period floor are one number.
        assert_eq!(period_of_hz(MAX_NATIVE_HZ), crate::vsync::MIN_PERIOD);
        assert_eq!(period_of_hz(120), Duration::from_nanos(8_333_333));
        assert_eq!(period_of_hz(240), Duration::from_nanos(4_166_667));
        assert_eq!(
            period_of_hz(0),
            Duration::from_secs(1),
            "0 Hz is taken as 1"
        );
    }
}
