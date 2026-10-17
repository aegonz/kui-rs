//! Live capabilities of the display a window is currently on.
//!
//! On macOS the framework reads `NSScreen.maximumFramesPerSecond`
//! (Monterey 12+) and `NSScreen.localizedName` directly via objc2-app-kit.
//! On macOS it also reads `NSScreen.minimumRefreshInterval` and
//! `maximumRefreshInterval` (macOS 12+) and `CGDisplayIsBuiltin`, which
//! decide whether the window presents at a variable rate (ADR-046
//! decision 30). On other platforms it reports whatever winit knows.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::time::Duration;

use kui_frame::vsync::rate::ScreenRates;

/// Snapshot of the display backing a single window at a point in time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// Human-readable monitor name, e.g. "Built-in Retina Display" or
    /// "DELL U2723QE". `None` when the platform refuses to provide one.
    pub monitor_name: Option<String>,
    /// The display mode's nominal refresh rate in milliHertz, as winit
    /// reports it (`CGDisplayModeGetRefreshRate` on macOS). A
    /// variable-refresh panel's momentary rate is not visible here. `None`
    /// if the platform reports no value.
    pub current_refresh_millihertz: Option<u32>,
    /// Maximum refresh rate the panel hardware advertises, in milliHertz
    /// (matches winit's native unit). On macOS this is
    /// `NSScreen.maximumFramesPerSecond` converted to milliHertz. On
    /// winit-only platforms this is the highest
    /// `VideoMode::refresh_rate_millihertz` seen for the monitor.
    /// `None` when the platform refuses to provide a value.
    pub max_refresh_millihertz: Option<u32>,
    /// `NSScreen.minimumRefreshInterval` (macOS 12+): the shortest time a
    /// frame stays on screen, which is the native period T. `None` off
    /// macOS, or for a value no display could have.
    pub min_refresh_interval: Option<Duration>,
    /// `NSScreen.maximumRefreshInterval`: longer than the minimum on a
    /// variable-refresh display (ProMotion, Adaptive-Sync), equal to it on
    /// a fixed-refresh one. `None` as for the minimum.
    pub max_refresh_interval: Option<Duration>,
    /// Whether the display is built in, such as a laptop's panel
    /// (`CGDisplayIsBuiltin`). `false` off macOS.
    pub built_in: bool,
}

impl DisplayInfo {
    /// `true` when the panel advertises a maximum refresh rate above 60 Hz.
    ///
    /// A logging aid only (the `kui::display` line): it calls a fixed
    /// 144 Hz external "high refresh", so the present mode reads
    /// [`Self::presents_at_variable_rate`] instead (ADR-046 decision 30).
    #[must_use]
    pub fn is_high_refresh_capable(&self) -> bool {
        matches!(self.max_refresh_millihertz, Some(mhz) if mhz > 60_000)
    }

    /// The display's native period T: its minimum refresh interval when
    /// known, which keeps a fractional rate such as 59.94 Hz exact, else
    /// the period of its maximum rate in whole Hz. `None` when neither is
    /// known.
    #[must_use]
    pub fn native_period(&self) -> Option<Duration> {
        self.screen_rates().native_period()
    }

    /// Whether the display refreshes at a variable rate: its maximum
    /// refresh interval is longer than its minimum.
    #[must_use]
    pub fn is_variable_refresh(&self) -> bool {
        self.screen_rates().is_variable_refresh()
    }

    /// Whether a window presents at a variable rate here, which makes
    /// Immediate safe for the low-latency profile (ADR-046 decision 30): a
    /// variable-refresh built-in panel, or full screen on any
    /// variable-refresh display. Adaptive-Sync scheduling applies only to
    /// full-screen apps, so a windowed window on an Adaptive-Sync external
    /// is composited at the mode's fixed rate.
    #[must_use]
    pub fn presents_at_variable_rate(&self, full_screen: bool) -> bool {
        self.is_variable_refresh() && (self.built_in || full_screen)
    }

    /// What NSScreen reported, in the units of `kui_frame`'s rate helpers.
    fn screen_rates(&self) -> ScreenRates {
        let seconds = |interval: Option<Duration>| interval.map_or(0.0, |d| d.as_secs_f64());
        ScreenRates {
            maximum_frames_per_second: self
                .max_refresh_millihertz
                .and_then(|mhz| isize::try_from(mhz.saturating_add(500) / 1_000).ok())
                .unwrap_or(0),
            minimum_refresh_interval_s: seconds(self.min_refresh_interval),
            maximum_refresh_interval_s: seconds(self.max_refresh_interval),
        }
    }
}

impl fmt::Display for DisplayInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "DisplayInfo(name={:?} current={:?}mHz max={:?}mHz min_interval={:?} max_interval={:?} built_in={} high_refresh={})",
            self.monitor_name,
            self.current_refresh_millihertz,
            self.max_refresh_millihertz,
            self.min_refresh_interval,
            self.max_refresh_interval,
            self.built_in,
            self.is_high_refresh_capable()
        )
    }
}

#[cfg(target_os = "macos")]
impl DisplayInfo {
    /// Snapshot the current display for a winit window on macOS.
    ///
    /// Reads:
    /// - `NSWindow.screen` (via `MonitorHandleExtMacOS::ns_screen`) to
    ///   identify which `NSScreen` the window is on
    /// - `NSScreen.maximumFramesPerSecond` (macOS 12+)
    /// - `NSScreen.minimumRefreshInterval` and `maximumRefreshInterval`
    ///   (macOS 12+)
    /// - `CGDisplayIsBuiltin` of the monitor's `CGDirectDisplayID`
    ///   (`native_id`)
    /// - `NSScreen.localizedName` for diagnostics
    /// - winit's `refresh_rate_millihertz()`: the display mode's nominal rate
    ///   (`CGDisplayModeGetRefreshRate`), not the rate a variable-refresh
    ///   panel runs at
    ///
    /// Returns `None` if winit cannot give us a monitor handle, or if
    /// `ns_screen()` returns `None` (rare; happens between Resign/Become-key
    /// cycles), or if this is called off the main thread.
    ///
    /// The three refresh reads are sent with no `respondsToSelector:`
    /// check, so this needs macOS 12: before it, `maximumFramesPerSecond`
    /// raises an unrecognized-selector exception instead of returning 0.
    pub fn for_window(window: &winit::window::Window) -> Option<Self> {
        use objc2::rc::Retained;
        use objc2_app_kit::NSScreen;
        use objc2_foundation::MainThreadMarker;
        use winit::platform::macos::MonitorHandleExtMacOS;

        // NSScreen methods are MainThreadOnly. We must be on the main thread
        // to call them. MainThreadMarker::new() returns None when called off
        // the main thread, giving us a safe fallback.
        let _mtm = MainThreadMarker::new()?;

        let monitor = window.current_monitor()?;
        let current_refresh_millihertz = monitor.refresh_rate_millihertz();

        // `ns_screen()` returns a raw pointer extracted from an internal
        // `Retained<NSScreen>` that winit drops at the end of its map closure.
        // We must retain before that temporary goes away.
        let ns_screen_ptr: *mut NSScreen = monitor.ns_screen()?.cast();

        // SAFETY: `ns_screen_ptr` came from a `Retained<NSScreen>` that winit
        // dropped immediately, but the pointer remains valid because NSScreen
        // instances are AppKit system singletons returned by `[NSScreen screens]`.
        // AppKit holds its own strong reference for the lifetime of the display
        // connection, so the screen object outlives this call regardless of the
        // Retained drop. `MainThreadMarker::new()` above ensures we're on the
        // main thread, satisfying NSScreen's threading contract.
        let screen: Retained<NSScreen> = unsafe { Retained::retain(ns_screen_ptr)? };

        // SAFETY: We are on the main thread (confirmed by _mtm above). The
        // selector exists from macOS 12, which this function needs (see its
        // doc). A reading of 0 maps to None.
        let fps_raw: isize = unsafe { screen.maximumFramesPerSecond() };
        // Convert Hz → milliHertz to match winit's native unit. checked_mul
        // guards against theoretical overflow (u32::MAX / 1000 ≈ 4.29 MHz,
        // far above any real refresh rate, but be explicit).
        let max_refresh_millihertz = u32::try_from(fps_raw)
            .ok()
            .filter(|&hz| hz > 0)
            .and_then(|hz| hz.checked_mul(1_000));

        // SAFETY: We are on the main thread.
        let monitor_name = Some(unsafe { screen.localizedName() }.to_string());

        // SAFETY: on the main thread (`_mtm` above). Both are macOS 12+
        // (NSScreen.h:105-120), as `maximumFramesPerSecond` above is. A
        // zero, negative or non-finite reading maps to `None`.
        let (shortest_s, longest_s) = unsafe {
            (
                screen.minimumRefreshInterval(),
                screen.maximumRefreshInterval(),
            )
        };
        // The monitor's `native_id` is its `CGDirectDisplayID`; the binding
        // is safe and needs no thread.
        let built_in = objc2_core_graphics_03::CGDisplayIsBuiltin(monitor.native_id());

        Some(Self {
            monitor_name,
            current_refresh_millihertz,
            max_refresh_millihertz,
            min_refresh_interval: refresh_interval(shortest_s),
            max_refresh_interval: refresh_interval(longest_s),
            built_in,
        })
    }
}

/// An NSScreen refresh interval in seconds, when it is a duration a display
/// could have (finite and positive).
#[cfg(target_os = "macos")]
fn refresh_interval(seconds: f64) -> Option<Duration> {
    Duration::try_from_secs_f64(seconds)
        .ok()
        .filter(|interval| !interval.is_zero())
}

#[cfg(not(target_os = "macos"))]
impl DisplayInfo {
    /// Non-macOS fallback: reports what winit's `MonitorHandle` knows.
    /// `max_refresh_millihertz` is approximated by the highest
    /// `VideoMode::refresh_rate_millihertz` the monitor advertises —
    /// exact on X11/Wayland exclusive fullscreen, best-effort hint in
    /// windowed mode.
    pub fn for_window(window: &winit::window::Window) -> Option<Self> {
        let monitor = window.current_monitor()?;
        let monitor_name = monitor.name();
        let current_refresh_millihertz = monitor.refresh_rate_millihertz();
        let max_refresh_millihertz = monitor
            .video_modes()
            .map(|m| m.refresh_rate_millihertz())
            .max();
        Some(Self {
            monitor_name,
            current_refresh_millihertz,
            max_refresh_millihertz,
            min_refresh_interval: None,
            max_refresh_interval: None,
            built_in: false,
        })
    }
}

/// The present-mode predicate a window last sent, and whether it waits on
/// a full-screen exit (decision 30; Codex E-4).
///
/// winit 0.30.13 sets `fullscreen()` at `windowWillEnterFullScreen:`, before
/// the enter's resizes, but clears it only at `windowDidExitFullScreen:`,
/// after the exit's resizes, and sends no window event then. So the exit's
/// last `Resized` still reads full screen. While full screen decides the
/// predicate (a variable-refresh display that is not built in), the host
/// re-reads it at every `about_to_wait` until it reads windowed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PresentCaps {
    /// The `safe_for_immediate` last sent in `DisplayCapsChanged`.
    sent: Option<bool>,
    /// Whether the window reads full screen on a display where that decides
    /// the predicate.
    watch_exit: bool,
}

impl PresentCaps {
    /// Record the window's display and full-screen state. Returns the
    /// `safe_for_immediate` to send when it differs from the last one sent.
    pub(crate) fn observe(&mut self, info: &DisplayInfo, full_screen: bool) -> Option<bool> {
        self.watch_exit = full_screen && info.is_variable_refresh() && !info.built_in;
        let safe = info.presents_at_variable_rate(full_screen);
        if self.sent == Some(safe) {
            return None;
        }
        self.sent = Some(safe);
        Some(safe)
    }

    /// Whether the host must re-read full screen at `about_to_wait`: the
    /// exit may complete with no window event.
    pub(crate) const fn watches_exit(&self) -> bool {
        self.watch_exit
    }
}

/// Store `info` as a window's cached display when a field changed. Returns
/// whether it did.
pub(crate) fn cache_display_info(cached: &RefCell<Option<DisplayInfo>>, info: DisplayInfo) -> bool {
    if cached.borrow().as_ref() == Some(&info) {
        return false;
    }
    *cached.borrow_mut() = Some(info);
    true
}

/// Re-derive a window's present-mode predicate from its cached display and
/// `full_screen` (decision 30). Returns the `safe_for_immediate` to send
/// when it changed, and whether the window has just started to wait on a
/// full-screen exit (Codex E-4). Nothing before the display is known.
pub(crate) fn next_present_caps(
    cached: &RefCell<Option<DisplayInfo>>,
    caps: &Cell<PresentCaps>,
    full_screen: bool,
) -> (Option<bool>, bool) {
    let info = cached.borrow();
    let Some(info) = info.as_ref() else {
        return (None, false);
    };
    let mut state = caps.get();
    let watched = state.watches_exit();
    let send = state.observe(info, full_screen);
    caps.set(state);
    (send, state.watches_exit() && !watched)
}

/// The host's answer to `AppCommand::NativePeriodChanged` (S-05), without
/// the window: cache the display it re-read (`fresh`; `None` when the
/// window is on no screen, which keeps the cached one), then re-derive
/// the predicate. Returns what [`next_present_caps`] returns.
pub(crate) fn reread_display_caps(
    fresh: Option<DisplayInfo>,
    full_screen: bool,
    cached: &RefCell<Option<DisplayInfo>>,
    caps: &Cell<PresentCaps>,
) -> (Option<bool>, bool) {
    if let Some(info) = fresh {
        cache_display_info(cached, info);
    }
    next_present_caps(cached, caps, full_screen)
}

/// One `about_to_wait` re-read of a window that waits on a full-screen
/// exit, which reads `full_screen` now. While it still reads full screen it
/// stays listed and nothing is sent; once it reads windowed, the predicate
/// is re-derived and it leaves the list. Returns the `safe_for_immediate`
/// to send, and whether the window stays listed.
pub(crate) fn poll_full_screen_exit(
    cached: &RefCell<Option<DisplayInfo>>,
    caps: &Cell<PresentCaps>,
    full_screen: bool,
) -> (Option<bool>, bool) {
    if full_screen {
        return (None, true);
    }
    (next_present_caps(cached, caps, false).0, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphics::select_present_mode;
    use wgpu::PresentMode;

    /// A display from its refresh range in Hz: NSScreen's
    /// `minimumRefreshInterval` is 1 / max, `maximumRefreshInterval` 1 / min.
    fn display(max_hz: u32, min_hz: u32, built_in: bool) -> DisplayInfo {
        DisplayInfo {
            monitor_name: None,
            current_refresh_millihertz: Some(max_hz * 1_000),
            max_refresh_millihertz: Some(max_hz * 1_000),
            min_refresh_interval: Some(Duration::from_secs(1) / max_hz),
            max_refresh_interval: Some(Duration::from_secs(1) / min_hz),
            built_in,
        }
    }

    /// A display that reports only a maximum rate, as winit's highest
    /// video mode does off macOS.
    fn rate_only(max_millihertz: Option<u32>) -> DisplayInfo {
        DisplayInfo {
            monitor_name: None,
            current_refresh_millihertz: max_millihertz,
            max_refresh_millihertz: max_millihertz,
            min_refresh_interval: None,
            max_refresh_interval: None,
            built_in: false,
        }
    }

    #[test]
    fn the_logging_predicate_keeps_its_sixty_hz_threshold() {
        assert!(display(120, 10, true).is_high_refresh_capable());
        assert!(!display(60, 60, false).is_high_refresh_capable());
        assert!(!rate_only(None).is_high_refresh_capable());
        // Why it no longer picks the present mode: a fixed 144 Hz external
        // is "high refresh" but presents at a fixed rate.
        assert!(display(144, 144, false).is_high_refresh_capable());
        assert!(!display(144, 144, false).presents_at_variable_rate(true));
    }

    #[test]
    fn only_a_built_in_panel_or_full_screen_presents_at_a_variable_rate() {
        // ProMotion (10 to 120 Hz, built in): windowed and in full screen.
        let promotion = display(120, 10, true);
        assert!(promotion.is_variable_refresh());
        assert!(promotion.presents_at_variable_rate(false));
        assert!(promotion.presents_at_variable_rate(true));
        // An Adaptive-Sync external (48 to 144 Hz): only in full screen,
        // because Adaptive-Sync scheduling applies only to full-screen apps.
        let external = display(144, 48, false);
        assert!(external.is_variable_refresh());
        assert!(!external.presents_at_variable_rate(false));
        assert!(external.presents_at_variable_rate(true));
        // Fixed 60, 144 and 240 Hz displays never do, built in or not.
        for hz in [60, 144, 240] {
            for built_in in [false, true] {
                let fixed = display(hz, hz, built_in);
                assert!(!fixed.is_variable_refresh(), "{hz} Hz");
                for full_screen in [false, true] {
                    assert!(!fixed.presents_at_variable_rate(full_screen), "{hz} Hz");
                }
            }
        }
        // Nothing known: fixed.
        assert!(!rate_only(Some(120_000)).presents_at_variable_rate(true));
    }

    #[test]
    fn the_low_latency_profile_takes_fifo_where_the_rate_is_fixed() {
        // Metal advertises exactly Fifo and Immediate.
        let modes = [PresentMode::Fifo, PresentMode::Immediate];
        let pick = |info: &DisplayInfo, full_screen| {
            select_present_mode(&modes, true, info.presents_at_variable_rate(full_screen))
        };
        assert_eq!(pick(&display(144, 144, false), false), PresentMode::Fifo);
        assert_eq!(pick(&display(144, 48, false), false), PresentMode::Fifo);
        assert_eq!(pick(&display(144, 48, false), true), PresentMode::Immediate);
        assert_eq!(pick(&display(120, 10, true), false), PresentMode::Immediate);
    }

    #[test]
    fn the_native_period_is_the_minimum_refresh_interval_else_the_maximum_rate() {
        let one_ns = Duration::from_nanos(1);
        let promotion = display(120, 10, true).native_period().expect("a period");
        assert!(
            promotion.abs_diff(Duration::from_nanos(8_333_333)) <= one_ns,
            "{promotion:?}"
        );
        // 59.94 Hz keeps its fraction through the interval.
        let ntsc = DisplayInfo {
            min_refresh_interval: Some(Duration::from_nanos(16_683_333)),
            max_refresh_interval: Some(Duration::from_nanos(16_683_333)),
            ..rate_only(Some(60_000))
        };
        let ntsc = ntsc.native_period().expect("a period");
        assert!(
            ntsc.abs_diff(Duration::from_nanos(16_683_333)) <= one_ns,
            "{ntsc:?}"
        );
        // Without intervals: the period of the maximum rate, rounded to
        // whole Hz.
        assert_eq!(
            rate_only(Some(59_940)).native_period(),
            Some(kui_frame::vsync::rate::period_of_hz(60))
        );
        assert_eq!(rate_only(None).native_period(), None);
    }

    #[test]
    fn a_full_screen_exit_that_completes_after_the_last_resize_restores_fifo() {
        // winit sets full screen before the enter's resizes but clears it
        // after the exit's, with no event; the host re-reads it at
        // about_to_wait while `watches_exit` holds.
        let external = display(144, 48, false);
        let mut caps = PresentCaps::default();
        // Windowed on an Adaptive-Sync external: Fifo.
        assert_eq!(caps.observe(&external, false), Some(false));
        assert!(!caps.watches_exit());
        // windowWillEnterFullScreen:, then the enter's resizes.
        assert_eq!(caps.observe(&external, true), Some(true));
        assert_eq!(caps.observe(&external, true), None);
        assert!(caps.watches_exit());
        // windowWillExitFullScreen:, then the exit's last resize while
        // fullscreen() still reads Some: nothing changes yet.
        assert_eq!(caps.observe(&external, true), None);
        assert!(caps.watches_exit(), "about_to_wait keeps re-reading");
        // windowDidExitFullScreen: clears it with no event; the next
        // about_to_wait reads windowed and restores Fifo.
        assert_eq!(caps.observe(&external, false), Some(false));
        assert!(!caps.watches_exit());
        assert_eq!(caps.observe(&external, false), None, "sent once");
    }

    #[test]
    fn full_screen_is_watched_only_where_it_decides_the_predicate() {
        // The ProMotion panel presents at a variable rate either way.
        let mut caps = PresentCaps::default();
        assert_eq!(caps.observe(&display(120, 10, true), true), Some(true));
        assert!(!caps.watches_exit());
        // A fixed 144 Hz display never does.
        let mut caps = PresentCaps::default();
        assert_eq!(caps.observe(&display(144, 144, false), true), Some(false));
        assert!(!caps.watches_exit());
    }

    #[test]
    fn a_native_period_change_rereads_the_display_and_flips_the_present_mode() {
        // S-05: the ProMotion panel set to a fixed 60 Hz in System
        // Settings. winit sends no event; the link's native period moves
        // from 8.33 to 16.67 ms, and the window task sends
        // NativePeriodChanged once.
        let cached = RefCell::new(None);
        let caps = Cell::new(PresentCaps::default());
        // create_window: the panel at 10 to 120 Hz, windowed: Immediate.
        assert!(cache_display_info(&cached, display(120, 10, true)));
        assert_eq!(
            next_present_caps(&cached, &caps, false),
            (Some(true), false)
        );
        // NativePeriodChanged: the host re-reads a fixed 60 Hz panel.
        let fixed = display(60, 60, true);
        assert_eq!(
            reread_display_caps(Some(fixed.clone()), false, &cached, &caps),
            (Some(false), false)
        );
        assert_eq!(cached.borrow().as_ref(), Some(&fixed));
        // The window task stages Fifo under the low-latency profile.
        let modes = [PresentMode::Fifo, PresentMode::Immediate];
        assert_eq!(select_present_mode(&modes, true, false), PresentMode::Fifo);
        // The same mode read again, or no screen, sends nothing.
        assert_eq!(
            reread_display_caps(Some(fixed), false, &cached, &caps),
            (None, false)
        );
        assert_eq!(
            reread_display_caps(None, false, &cached, &caps),
            (None, false)
        );
        // Back to ProMotion: Immediate again.
        assert_eq!(
            reread_display_caps(Some(display(120, 10, true)), false, &cached, &caps),
            (Some(true), false)
        );
    }

    #[test]
    fn the_cache_and_the_exit_watch_report_only_what_changed() {
        let cached = RefCell::new(None);
        let caps = Cell::new(PresentCaps::default());
        let external = display(144, 48, false);
        // The same display read again is not a change.
        assert!(cache_display_info(&cached, external.clone()));
        assert!(!cache_display_info(&cached, external.clone()));
        // A window on no screen keeps the display it was last read on.
        assert_eq!(
            reread_display_caps(None, false, &cached, &caps),
            (Some(false), false)
        );
        assert_eq!(cached.borrow().as_ref(), Some(&external));
        // Full screen on an Adaptive-Sync external starts the exit watch
        // once; further reads in full screen do not start it again.
        assert_eq!(next_present_caps(&cached, &caps, true), (Some(true), true));
        assert_eq!(next_present_caps(&cached, &caps, true), (None, false));
        assert!(caps.get().watches_exit());
        // The exit ends the watch, and the next full-screen enter starts
        // it again.
        assert_eq!(
            next_present_caps(&cached, &caps, false),
            (Some(false), false)
        );
        assert_eq!(next_present_caps(&cached, &caps, true), (Some(true), true));
    }

    #[test]
    fn the_exit_watch_polls_until_the_window_reads_windowed() {
        let cached = RefCell::new(None);
        let caps = Cell::new(PresentCaps::default());
        assert!(cache_display_info(&cached, display(144, 48, false)));
        assert_eq!(next_present_caps(&cached, &caps, true), (Some(true), true));
        // The exit's last resize has come and gone, and the window still
        // reads full screen: it stays listed, and nothing is sent.
        assert_eq!(poll_full_screen_exit(&cached, &caps, true), (None, true));
        // It reads windowed: Fifo goes back, and it leaves the list.
        assert_eq!(
            poll_full_screen_exit(&cached, &caps, false),
            (Some(false), false)
        );
        assert!(!caps.get().watches_exit());
        // Listed again once windowed, it leaves the list and sends nothing.
        assert_eq!(poll_full_screen_exit(&cached, &caps, false), (None, false));
    }

    #[test]
    fn nothing_is_sent_before_the_display_is_known() {
        let cached = RefCell::new(None);
        let caps = Cell::new(PresentCaps::default());
        assert_eq!(next_present_caps(&cached, &caps, true), (None, false));
        assert_eq!(caps.get(), PresentCaps::default());
    }
}
