//! The active displays, by system id, for opening a window on one
//! (`WindowOptions::display`).
//!
//! macOS reads them from CoreGraphics only: plain queries that need no
//! window, no `NSApplication` and no main thread, and that change nothing.
//! Other platforms list none.

/// A display's bounds in global logical points: the main display's top-left
/// is the origin and y grows down, as window positions are given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayBounds {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub width: f64,
    /// Height.
    pub height: f64,
}

/// One active display.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ActiveDisplay {
    /// The system id (`CGDirectDisplayID`), which winit's
    /// `MonitorHandle::native_id` reports for the same display.
    pub id: u32,
    /// The built-in panel.
    pub built_in: bool,
    /// The main display, where a window opens when none is named.
    pub main: bool,
    /// Its bounds.
    pub bounds: DisplayBounds,
    /// Its current mode's refresh rate (`CGDisplayModeGetRefreshRate`), in
    /// mHz; `None` when the mode reports none.
    pub refresh_millihertz: Option<u32>,
}

/// The most displays listed.
#[cfg(target_os = "macos")]
const MAX_DISPLAYS: usize = 16;

/// Every active display, the main one first.
#[cfg(target_os = "macos")]
pub fn active_displays() -> Vec<ActiveDisplay> {
    use objc2_core_graphics_03::{
        CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin, CGDisplayMode, CGError,
        CGGetActiveDisplayList, CGMainDisplayID,
    };

    let mut ids = [0_u32; MAX_DISPLAYS];
    let mut count = 0_u32;
    // SAFETY: `ids` has room for `MAX_DISPLAYS` ids and `count` is a valid
    // out-pointer; CoreGraphics writes at most that many.
    let status =
        unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &raw mut count) };
    if status != CGError::Success {
        tracing::warn!(status = status.0, "CGGetActiveDisplayList failed");
        return Vec::new();
    }
    let main = CGMainDisplayID();
    let mut displays: Vec<ActiveDisplay> = ids[..(count as usize).min(MAX_DISPLAYS)]
        .iter()
        .map(|&id| {
            let bounds = CGDisplayBounds(id);
            let refresh_hz = CGDisplayCopyDisplayMode(id)
                .map_or(0.0, |mode| CGDisplayMode::refresh_rate(Some(&mode)));
            ActiveDisplay {
                id,
                built_in: CGDisplayIsBuiltin(id),
                main: id == main,
                bounds: DisplayBounds {
                    x: bounds.origin.x,
                    y: bounds.origin.y,
                    width: bounds.size.width,
                    height: bounds.size.height,
                },
                refresh_millihertz: refresh_millihertz(refresh_hz),
            }
        })
        .collect();
    displays.sort_by_key(|display| !display.main);
    displays
}

/// Every active display: none off macOS.
#[cfg(not(target_os = "macos"))]
pub fn active_displays() -> Vec<ActiveDisplay> {
    Vec::new()
}

/// A mode's refresh rate in Hz as mHz, `None` for a mode that reports none
/// (0, or not a finite positive rate).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn refresh_millihertz(hz: f64) -> Option<u32> {
    (hz.is_finite() && hz > 0.0 && hz < f64::from(u32::MAX) / 1_000.0)
        .then(|| (hz * 1_000.0).round() as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mode_rate_reads_in_millihertz_or_not_at_all() {
        assert_eq!(refresh_millihertz(120.0), Some(120_000));
        assert_eq!(refresh_millihertz(59.94), Some(59_940));
        assert_eq!(refresh_millihertz(0.0), None, "a mode with no rate");
        assert_eq!(refresh_millihertz(f64::NAN), None);
        assert_eq!(refresh_millihertz(-60.0), None);
    }

    /// The listing reads the machine's displays: whatever it finds, the
    /// main one comes first and is the only main one. A machine with no
    /// display (a headless runner) lists none.
    #[test]
    fn the_main_display_comes_first() {
        let displays = active_displays();
        if let Some(first) = displays.first() {
            assert!(first.main, "{displays:?}");
        }
        assert!(displays.iter().filter(|display| display.main).count() <= 1);
        let mut ids: Vec<u32> = displays.iter().map(|display| display.id).collect();
        ids.dedup();
        assert_eq!(ids.len(), displays.len(), "each display once");
    }
}
