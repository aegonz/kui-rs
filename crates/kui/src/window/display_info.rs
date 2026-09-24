//! Live capabilities of the display a window is currently on.
//!
//! On macOS the framework reads `NSScreen.maximumFramesPerSecond`
//! (Monterey 12+) and `NSScreen.localizedName` directly via objc2-app-kit.
//! On other platforms it reports whatever winit knows.

use std::fmt;

/// Snapshot of the display backing a single window at a point in time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayInfo {
    /// Human-readable monitor name, e.g. "Built-in Retina Display" or
    /// "DELL U2723QE". `None` when the platform refuses to provide one.
    pub monitor_name: Option<String>,
    /// Current refresh rate in milliHertz (matches winit's unit). `None`
    /// if the platform reports no value.
    pub current_refresh_millihertz: Option<u32>,
    /// Maximum refresh rate the panel hardware advertises, in milliHertz
    /// (matches winit's native unit). On macOS this is
    /// `NSScreen.maximumFramesPerSecond` converted to milliHertz. On
    /// winit-only platforms this is the highest
    /// `VideoMode::refresh_rate_millihertz` seen for the monitor.
    /// `None` when the platform refuses to provide a value.
    pub max_refresh_millihertz: Option<u32>,
}

impl DisplayInfo {
    /// `true` when the panel advertises a maximum refresh rate above the
    /// conventional 60 Hz ceiling. Indicates a ProMotion-class (Apple) or
    /// VRR-capable (FreeSync/G-Sync) display under typical conditions.
    #[must_use]
    pub fn is_high_refresh_capable(&self) -> bool {
        matches!(self.max_refresh_millihertz, Some(mhz) if mhz > 60_000)
    }
}

impl fmt::Display for DisplayInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "DisplayInfo(name={:?} current={:?}mHz max={:?}mHz high_refresh={})",
            self.monitor_name,
            self.current_refresh_millihertz,
            self.max_refresh_millihertz,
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
    /// - `NSScreen.maximumFramesPerSecond` (macOS 12+; older OSes return 0)
    /// - `NSScreen.localizedName` for diagnostics
    /// - winit's `refresh_rate_millihertz()` for the current adaptive rate
    ///
    /// Returns `None` if winit cannot give us a monitor handle, or if
    /// `ns_screen()` returns `None` (rare; happens between Resign/Become-key
    /// cycles), or if this is called off the main thread.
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

        // SAFETY: We are on the main thread (confirmed by _mtm above).
        // maximumFramesPerSecond returns 0 on macOS < 12; we map 0 → None.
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

        Some(Self {
            monitor_name,
            current_refresh_millihertz,
            max_refresh_millihertz,
        })
    }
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
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn high_refresh_threshold_lives_above_sixty_hz() {
        let promotion = DisplayInfo {
            monitor_name: Some("Built-in".into()),
            current_refresh_millihertz: Some(120_000),
            max_refresh_millihertz: Some(120_000),
        };
        assert!(promotion.is_high_refresh_capable());
    }

    #[test]
    fn standard_sixty_hz_is_not_high_refresh() {
        let standard = DisplayInfo {
            monitor_name: None,
            current_refresh_millihertz: Some(60_000),
            max_refresh_millihertz: Some(60_000),
        };
        assert!(!standard.is_high_refresh_capable());
    }

    #[test]
    fn unknown_max_is_not_high_refresh() {
        let unknown = DisplayInfo {
            monitor_name: None,
            current_refresh_millihertz: None,
            max_refresh_millihertz: None,
        };
        assert!(!unknown.is_high_refresh_capable());
    }
}
