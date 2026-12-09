//! Live capabilities of the display a window is currently on.
//!
//! On macOS the framework reads `NSScreen.maximumFramesPerSecond`
//! (Monterey 12+) and `NSScreen.localizedName` directly via objc2-app-kit.
//! On macOS it also reads `NSScreen.minimumRefreshInterval` and
//! `maximumRefreshInterval` (macOS 12+) and `CGDisplayIsBuiltin`. On
//! other platforms it reports whatever winit knows.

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
    /// The screen's maximum drawable size in device pixels
    /// (`NSScreen.frame.size * NSScreen.backingScaleFactor` on macOS, or
    /// `MonitorHandle::size` off macOS). `None` when the platform reports no
    /// positive finite size.
    pub max_drawable_px: Option<(u32, u32)>,
}

impl DisplayInfo {
    /// `true` when the panel advertises a maximum refresh rate above 60 Hz.
    ///
    /// A logging aid only (the `kui::display` line): it calls a fixed
    /// 144 Hz external "high refresh". The present mode does not read it.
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
            "DisplayInfo(name={:?} current={:?}mHz max={:?}mHz min_interval={:?} max_interval={:?} built_in={} high_refresh={} max_drawable_px={:?})",
            self.monitor_name,
            self.current_refresh_millihertz,
            self.max_refresh_millihertz,
            self.min_refresh_interval,
            self.max_refresh_interval,
            self.built_in,
            self.is_high_refresh_capable(),
            self.max_drawable_px,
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
        use objc2_06::MainThreadMarker;
        use objc2_06::rc::Retained;
        use objc2_app_kit_03::NSScreen;
        use winit::platform::macos::MonitorHandleExtMacOS;

        use crate::ns_string::utf8_of;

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

        // On the main thread (`_mtm` above). The selector exists from macOS
        // 12, which this function needs (see its doc). A reading of 0 maps
        // to None.
        let fps_raw: isize = screen.maximumFramesPerSecond();
        // Convert Hz → milliHertz to match winit's native unit. checked_mul
        // guards against theoretical overflow (u32::MAX / 1000 ≈ 4.29 MHz,
        // far above any real refresh rate, but be explicit).
        let max_refresh_millihertz = u32::try_from(fps_raw)
            .ok()
            .filter(|&hz| hz > 0)
            .and_then(|hz| hz.checked_mul(1_000));

        // Read checked: a name with no UTF-8 form is empty.
        let monitor_name =
            Some(utf8_of(&screen.localizedName(), str::to_owned).unwrap_or_default());

        // On the main thread (`_mtm` above). Both are macOS 12+
        // (NSScreen.h:105-120), as `maximumFramesPerSecond` above is. A
        // zero, negative or non-finite reading maps to `None`.
        let (shortest_s, longest_s) = (
            screen.minimumRefreshInterval(),
            screen.maximumRefreshInterval(),
        );
        // The monitor's `native_id` is its `CGDirectDisplayID`; the binding
        // is safe and needs no thread.
        let built_in = objc2_core_graphics_03::CGDisplayIsBuiltin(monitor.native_id());
        // On the main thread (`_mtm` above): the screen's logical frame times
        // its backing scale factor (`NSScreen.backingScaleFactor`, read through
        // winit's monitor handle) gives the largest Metal drawable a window on
        // this screen can occupy, even under scaled display modes.
        let frame = screen.frame();
        let backing_scale = monitor.scale_factor();
        let max_drawable_px =
            screen_drawable_px(frame.size.width, frame.size.height, backing_scale);

        Some(Self {
            monitor_name,
            current_refresh_millihertz,
            max_refresh_millihertz,
            min_refresh_interval: refresh_interval(shortest_s),
            max_refresh_interval: refresh_interval(longest_s),
            built_in,
            max_drawable_px,
        })
    }
}

/// Convert a screen's frame size in points and its backing scale factor into
/// maximum drawable pixels `(width, height)`, or `None` when any input is
/// non-finite, non-positive, or overflows `u32`.
#[cfg(any(test, target_os = "macos"))]
fn screen_drawable_px(width_pt: f64, height_pt: f64, backing_scale: f64) -> Option<(u32, u32)> {
    if !width_pt.is_finite()
        || !height_pt.is_finite()
        || !backing_scale.is_finite()
        || width_pt <= 0.0
        || height_pt <= 0.0
        || backing_scale <= 0.0
    {
        return None;
    }
    let width = (width_pt * backing_scale).round();
    let height = (height_pt * backing_scale).round();
    if !width.is_finite()
        || !height.is_finite()
        || width < 1.0
        || height < 1.0
        || width > f64::from(u32::MAX)
        || height > f64::from(u32::MAX)
    {
        return None;
    }
    Some((width as u32, height as u32))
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
        let size = monitor.size();
        let max_drawable_px =
            (size.width > 0 && size.height > 0).then_some((size.width, size.height));
        Some(Self {
            monitor_name,
            current_refresh_millihertz,
            max_refresh_millihertz,
            min_refresh_interval: None,
            max_refresh_interval: None,
            built_in: false,
            max_drawable_px,
        })
    }
}

/// The display a window is on, read on the main thread: its system id
/// beside its [`DisplayInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowDisplay {
    /// The system id (`CGDirectDisplayID`, winit's `native_id`).
    pub id: u32,
    /// Its name, refresh rates and whether it is built in.
    pub info: DisplayInfo,
}

impl WindowDisplay {
    /// Read the display `window` is on, on the main thread. `None` off the
    /// main thread, while the window is on no screen, or off macOS.
    pub fn for_window(window: &winit::window::Window) -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::MonitorHandleExtMacOS;

            let info = DisplayInfo::for_window(window)?;
            let id = window.current_monitor()?.native_id();
            Some(Self { id, info })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = window;
            None
        }
    }
}

impl WindowDisplay {
    /// The display as the window loop's pacer reads it
    /// ([`kui_frame::Pacer::follow`]): its id, native period, and whether
    /// its rate varies (ProMotion, Adaptive-Sync) or is fixed. `None` when
    /// the period is unknown.
    #[must_use]
    pub fn pace_display(&self) -> Option<kui_frame::PaceDisplay> {
        let period_ns = u64::try_from(self.info.native_period()?.as_nanos()).ok()?;
        let kind = if self.info.is_variable_refresh() {
            kui_frame::RefreshKind::Adaptive
        } else {
            kui_frame::RefreshKind::Fixed
        };
        Some(kui_frame::PaceDisplay {
            id: self.id,
            period_ns,
            kind,
        })
    }

    /// The screen's maximum drawable size in device pixels, when known.
    #[must_use]
    pub const fn max_drawable_px(&self) -> Option<(u32, u32)> {
        self.info.max_drawable_px
    }

    /// The pacer display paired with its maximum drawable size in device
    /// pixels ([`DisplayTarget`]). `None` when the refresh period is unknown.
    #[must_use]
    pub fn display_target(&self) -> Option<DisplayTarget> {
        Some(DisplayTarget {
            display: self.pace_display()?,
            max_drawable_px: self.info.max_drawable_px,
        })
    }
}

/// The display state a host tracks for [`crate::event::WindowEvent::DisplayChanged`].
///
/// Tracks both the pacer's display identity/rate/kind and the screen's maximum
/// drawable pixel size, so a resolution or scale change at the same refresh
/// rate still fires `DisplayChanged`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayTarget {
    /// The display as the pacer reads it.
    pub display: kui_frame::PaceDisplay,
    /// The screen's maximum drawable size in device pixels, when known.
    pub max_drawable_px: Option<(u32, u32)>,
}

impl DisplayTarget {
    /// Compare `current` against `last`; when `current` is `Some` and differs
    /// in display id, refresh rate/kind, or `max_drawable_px`, update `last`
    /// and return the [`crate::event::WindowEvent::DisplayChanged`] to send.
    /// A `None` reading leaves `last` unchanged and returns `None`.
    pub fn update(
        last: &mut Option<Self>,
        current: Option<Self>,
    ) -> Option<crate::event::WindowEvent> {
        let next = current?;
        if *last == Some(next) {
            return None;
        }
        *last = Some(next);
        Some(crate::event::WindowEvent::DisplayChanged {
            display: next.display,
            max_drawable_px: next.max_drawable_px,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            max_drawable_px: Some((3024, 1964)),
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
            max_drawable_px: None,
        }
    }

    #[test]
    fn the_logging_predicate_keeps_its_sixty_hz_threshold() {
        assert!(display(120, 10, true).is_high_refresh_capable());
        assert!(!display(60, 60, false).is_high_refresh_capable());
        assert!(!rate_only(None).is_high_refresh_capable());
        // A fixed 144 Hz external is "high refresh" without being
        // variable-refresh.
        assert!(display(144, 144, false).is_high_refresh_capable());
        assert!(!display(144, 144, false).is_variable_refresh());
    }

    #[test]
    fn only_a_refresh_range_is_variable_refresh() {
        // ProMotion (10 to 120 Hz) and an Adaptive-Sync external (48 to
        // 144 Hz) are; fixed 60, 144 and 240 Hz displays are not.
        assert!(display(120, 10, true).is_variable_refresh());
        assert!(display(144, 48, false).is_variable_refresh());
        for hz in [60, 144, 240] {
            assert!(!display(hz, hz, false).is_variable_refresh(), "{hz} Hz");
        }
        // Nothing known: fixed.
        assert!(!rate_only(Some(120_000)).is_variable_refresh());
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

    /// The pacer's view of a display: the 165 Hz DELL is fixed and fast
    /// (three drawables), the 75 Hz LG fixed (two), the ProMotion panel
    /// adaptive (two); a display with no known rate has none.
    #[test]
    fn the_pacer_reads_a_displays_id_period_and_kind() {
        use kui_frame::{PaceDisplay, RefreshKind};

        let on = |id, info| WindowDisplay { id, info };
        let dell = on(2, display(165, 165, false)).pace_display();
        assert_eq!(
            dell,
            Some(PaceDisplay {
                id: 2,
                period_ns: 6_060_606,
                kind: RefreshKind::Fixed,
            })
        );
        assert_eq!(dell.map(|d| d.drawables()), Some(3));
        let lg = on(3, display(75, 75, false)).pace_display();
        assert_eq!(
            lg.map(|d| (d.kind, d.drawables())),
            Some((RefreshKind::Fixed, 2))
        );
        let panel = on(1, display(120, 10, true)).pace_display();
        assert_eq!(
            panel.map(|d| (d.id, d.kind, d.drawables())),
            Some((1, RefreshKind::Adaptive, 2))
        );
        assert_eq!(on(4, rate_only(None)).pace_display(), None);
    }

    /// Screen drawable size multiplies the screen frame in points by the
    /// backing scale factor (handling scaled Retina modes) and rejects zero,
    /// negative, non-finite, or overflowing values.
    #[test]
    fn screen_drawable_px_multiplies_frame_by_backing_scale_and_rejects_invalid_values() {
        // Built-in 14" Retina panel: 1512x982 pt at 2x -> 3024x1964 px.
        assert_eq!(screen_drawable_px(1512.0, 982.0, 2.0), Some((3024, 1964)));
        // Scaled external ("Looks like 2560x1440" at 2x -> 5120x2880 backing).
        assert_eq!(screen_drawable_px(2560.0, 1440.0, 2.0), Some((5120, 2880)));
        // 1x native 4K and fractional 1.5x scaling.
        assert_eq!(screen_drawable_px(3840.0, 2160.0, 1.0), Some((3840, 2160)));
        assert_eq!(screen_drawable_px(1280.0, 720.0, 1.5), Some((1920, 1080)));
        // Reject zero, negative, NaN, infinity, and u32 overflow.
        assert_eq!(screen_drawable_px(0.0, 982.0, 2.0), None);
        assert_eq!(screen_drawable_px(1512.0, 0.0, 2.0), None);
        assert_eq!(screen_drawable_px(1512.0, 982.0, 0.0), None);
        assert_eq!(screen_drawable_px(-1512.0, 982.0, 2.0), None);
        assert_eq!(screen_drawable_px(1512.0, 982.0, -2.0), None);
        assert_eq!(screen_drawable_px(f64::NAN, 982.0, 2.0), None);
        assert_eq!(screen_drawable_px(f64::INFINITY, 982.0, 2.0), None);
        assert_eq!(screen_drawable_px(1512.0, 982.0, f64::INFINITY), None);
        assert_eq!(
            screen_drawable_px(f64::from(u32::MAX), 100.0, 2.0),
            None,
            "overflow past u32::MAX"
        );
    }

    /// `DisplayTarget::update` emits `WindowEvent::DisplayChanged` when the
    /// screen's max drawable size changes at the same refresh rate, and stays
    /// quiet when both display and size are unchanged or the monitor is absent.
    #[test]
    fn display_target_fires_on_size_or_mode_change_at_the_same_rate() {
        use crate::event::WindowEvent;

        let panel_2x = WindowDisplay {
            id: 1,
            info: DisplayInfo {
                max_drawable_px: Some((3024, 1964)),
                ..display(120, 10, true)
            },
        };
        let panel_scaled = WindowDisplay {
            id: 1,
            info: DisplayInfo {
                max_drawable_px: Some((3600, 2338)),
                ..display(120, 10, true)
            },
        };
        assert_eq!(
            panel_2x.pace_display(),
            panel_scaled.pace_display(),
            "same display id, kind, and refresh rate"
        );

        let mut last = panel_2x.display_target();
        assert_eq!(
            last.and_then(|t| t.max_drawable_px),
            Some((3024, 1964)),
            "opening target carries max drawable size"
        );
        // Same display and same size: no event.
        assert!(DisplayTarget::update(&mut last, panel_2x.display_target()).is_none());
        // Temporarily off-screen (None): keeps last and emits nothing.
        assert!(DisplayTarget::update(&mut last, None).is_none());
        assert_eq!(last, panel_2x.display_target());
        // Mode/size change at the same rate: emits DisplayChanged with new size.
        let event = DisplayTarget::update(&mut last, panel_scaled.display_target());
        assert!(matches!(
            event,
            Some(WindowEvent::DisplayChanged {
                display,
                max_drawable_px: Some((3600, 2338)),
            }) if display == panel_scaled.pace_display().unwrap()
        ));
        assert_eq!(last, panel_scaled.display_target());
        // Repeating the new mode emits nothing.
        assert!(DisplayTarget::update(&mut last, panel_scaled.display_target()).is_none());
    }
}
