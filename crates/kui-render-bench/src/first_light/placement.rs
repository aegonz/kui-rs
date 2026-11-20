//! Where the window goes, and whether a run stayed on the display it named
//! (a run that did not is refused): pure decisions, headless.
//!
//! - [`place`]: the window's frame inside the display's visible frame
//!   (AppKit's coordinates: origin at the main display's bottom left, y up).
//! - [`inside`]: the window's on-screen bounds inside the display's bounds
//!   (the window server's coordinates: origin at the main display's top
//!   left, y down; `CGDisplayBounds` and `kCGWindowBounds` share them).
//! - [`link_rate_hz`], [`display_rate_hz`], [`rate_within`]: the rate of
//!   the display the window is on against the named display's refresh.
//! - [`verdict`]: the run is refused, with a one-line reason, or kept.

use serde::Serialize;

/// The most the window's display rate may differ from the named
/// display's refresh, as a share of the refresh.
pub const RATE_TOLERANCE: f64 = 0.05;

/// A rectangle in points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    fn max_x(self) -> f64 {
        self.x + self.width
    }

    fn max_y(self) -> f64 {
        self.y + self.height
    }
}

impl std::fmt::Display for Rect {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "x={} y={} {}x{} pt",
            self.x, self.y, self.width, self.height
        )
    }
}

/// The window's frame and content size after [`place`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Placement {
    /// The whole window, title bar included, in AppKit's coordinates.
    pub frame: Rect,
    /// The content size, points: the asked size, cut to fit if needed.
    pub content: (f64, f64),
}

/// The window's frame at the top left of a display's visible frame.
///
/// `visible` is in AppKit's coordinates (y up; the menu bar and the Dock
/// left out), `chrome` is the frame minus the content, and `content` the
/// asked content size, all in points. A content side too big for the
/// visible frame is cut to fit.
pub fn place(visible: Rect, chrome: (f64, f64), content: (f64, f64)) -> Placement {
    let width = content.0.min(visible.width - chrome.0).max(1.0);
    let height = content.1.min(visible.height - chrome.1).max(1.0);
    let (frame_width, frame_height) = (width + chrome.0, height + chrome.1);
    Placement {
        frame: Rect::new(
            visible.x,
            visible.max_y() - frame_height,
            frame_width,
            frame_height,
        ),
        content: (width, height),
    }
}

/// `window` lies wholly inside `display` (both in the window server's
/// coordinates). Edges may touch: a window flush with the seam between
/// two displays is inside the one it is on and not the other.
pub fn inside(window: Rect, display: Rect) -> bool {
    window.width > 0.0
        && window.height > 0.0
        && window.x >= display.x
        && window.y >= display.y
        && window.max_x() <= display.max_x()
        && window.max_y() <= display.max_y()
}

/// The rate of the display the window is on, in Hz, and the periods read.
///
/// One second over the median native period of the run's display-link
/// ticks (the view's link follows the screen the view is on); `None` with
/// no tick.
///
/// Not presents per second: those are not the refresh. The built-in
/// panel's valid runs at `--bars-ms 1` presented 110.5 to 118.1 per second
/// at 120 Hz (frames the loop does not produce leave gaps), and with
/// display sync off, which the demo no longer offers, an external's
/// presents were not tied to its refresh (a 165 Hz run presented 177 per
/// second). Both are recorded beside it.
pub fn link_rate_hz(periods_ns: impl IntoIterator<Item = u64>) -> (Option<f64>, usize) {
    let mut periods: Vec<u64> = periods_ns.into_iter().filter(|p| *p > 0).collect();
    let count = periods.len();
    if count == 0 {
        return (None, 0);
    }
    periods.sort_unstable();
    (Some(1e9 / periods[count / 2] as f64), count)
}

/// One second over the median interval between consecutive times
/// (`presented_ns`, in order), for the record; `None` under two times.
pub fn median_interval_hz(presented_ns: impl IntoIterator<Item = u64>) -> Option<f64> {
    let mut previous = None;
    let mut intervals: Vec<u64> = Vec::new();
    for at in presented_ns {
        if let Some(before) = previous
            && at > before
        {
            intervals.push(at - before);
        }
        previous = Some(at);
    }
    intervals.sort_unstable();
    intervals
        .get(intervals.len() / 2)
        .map(|median| 1e9 / *median as f64)
}

/// The display's refresh in Hz from winit's `refresh_rate_millihertz`
/// (the display mode's rate, else its display link's nominal period);
/// `None` with neither.
pub fn display_rate_hz(reported_millihertz: Option<u32>) -> Option<f64> {
    reported_millihertz
        .filter(|mhz| *mhz > 0)
        .map(|mhz| f64::from(mhz) / 1000.0)
}

/// `measured` is within [`RATE_TOLERANCE`] of `expected`.
pub fn rate_within(measured: f64, expected: f64) -> bool {
    expected > 0.0 && (measured - expected).abs() <= RATE_TOLERANCE * expected
}

/// The rate half of the check, as written into the run's files.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct RateCheck {
    /// The named display's refresh ([`display_rate_hz`]).
    pub expected_hz: Option<f64>,
    /// The display the window is on ([`link_rate_hz`]): it decides.
    pub link_hz: Option<f64>,
    /// The frames that carried a tick's native period.
    pub periods: usize,
    pub tolerance: f64,
    /// For the record only: presents over the run's length, and one second
    /// over the median interval between consecutive exact presented times.
    pub presents_per_s: f64,
    pub glass_rate_hz: Option<f64>,
}

/// The run's display check, as written into its summary and frame-file
/// header.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct DisplayCheck {
    pub display_id: u32,
    /// Where both bounds were read; see `window::BOUNDS_SOURCE`.
    pub bounds_source: &'static str,
    pub display_bounds: Option<Rect>,
    /// The window at the run's end. Only the end is read: a read at the
    /// first not-occluded report, during the open animation, gave a rect
    /// of nearly the window's size shifted 2166 pt sideways, across two
    /// displays, on a run whose window was where it was put.
    pub window: WindowRead,
    pub rate: RateCheck,
    /// The one-line reason the run is refused; `None` keeps it.
    pub refused: Option<String>,
}

/// What the window server says of the window at the run's end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct WindowRead {
    /// The window reported visible (and so has a window number).
    pub visible: bool,
    /// Its bounds; `None` if the window server has no record of it.
    pub bounds: Option<Rect>,
    /// `kCGWindowIsOnscreen`: not on another Space, not minimized.
    pub onscreen: bool,
}

/// The run's verdict from the bounds and the rate: `Some(reason)`, every
/// failed rule in one line, refuses it.
pub fn verdict(
    display_id: u32,
    display: Option<Rect>,
    window: WindowRead,
    rate: &RateCheck,
) -> Option<String> {
    let mut failed = Vec::new();
    match (display, window.bounds) {
        (None, _) => failed.push(format!("display {display_id}'s bounds could not be read")),
        _ if !window.visible => failed.push("the window never reported visible".to_owned()),
        (_, None) => failed.push("the window server had no bounds for the window".to_owned()),
        (Some(display), Some(bounds)) => {
            if !window.onscreen {
                failed.push("the window is not on screen".to_owned());
            }
            if !inside(bounds, display) {
                failed.push(format!(
                    "the window ({bounds}) is not inside display {display_id} ({display})"
                ));
            }
        }
    }
    match (rate.expected_hz, rate.link_hz) {
        (None, _) => failed.push(format!(
            "display {display_id} has no refresh rate to check against"
        )),
        (_, None) => {
            failed.push("no display-link tick to read the window's display rate from".to_owned());
        }
        (Some(expected), Some(link)) if !rate_within(link, expected) => failed.push(format!(
            "the window's display refreshes at {link:.1} Hz, more than {:.0} % from display \
             {display_id}'s {expected:.1} Hz",
            RATE_TOLERANCE * 100.0
        )),
        _ => {}
    }
    (!failed.is_empty()).then(|| failed.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The owner's rig: the panel (main) at the origin, an external to its
    /// right, sharing the seam at x = 1512.
    const PANEL: Rect = Rect::new(0.0, 0.0, 1512.0, 982.0);
    const RIGHT: Rect = Rect::new(1512.0, 0.0, 2560.0, 1440.0);
    const ON_RIGHT: WindowRead = seen(Rect::new(1512.0, 25.0, 1512.0, 949.0));
    /// A misplaced run of the 2026-11-19 sitting: the window on the panel
    /// under its menu bar.
    const MISPLACED: WindowRead = seen(Rect::new(0.0, 33.0, 1512.0, 949.0));

    const fn seen(bounds: Rect) -> WindowRead {
        WindowRead {
            visible: true,
            bounds: Some(bounds),
            onscreen: true,
        }
    }

    fn rate(expected: Option<f64>, link: Option<f64>) -> RateCheck {
        RateCheck {
            expected_hz: expected,
            link_hz: link,
            periods: 600,
            tolerance: RATE_TOLERANCE,
            ..RateCheck::default()
        }
    }

    #[test]
    fn place_puts_the_frame_at_the_visible_top_left() {
        // An external's visible frame (AppKit, y up), below a 25 pt menu
        // bar; a 32 pt title bar.
        let visible = Rect::new(1512.0, -458.0, 2560.0, 1415.0);
        let placed = place(visible, (0.0, 32.0), (1512.0, 917.0));
        assert_eq!(placed.content, (1512.0, 917.0));
        assert_eq!(
            placed.frame,
            Rect::new(1512.0, 1415.0 - 458.0 - 949.0, 1512.0, 949.0)
        );
    }

    #[test]
    fn place_cuts_a_window_too_big_for_the_display() {
        let visible = Rect::new(0.0, 0.0, 1280.0, 775.0);
        let placed = place(visible, (0.0, 32.0), (1512.0, 917.0));
        assert_eq!(placed.content, (1280.0, 743.0));
        assert_eq!(placed.frame, visible);
    }

    #[test]
    fn bounds_inside_and_outside() {
        assert!(inside(MISPLACED.bounds.unwrap(), PANEL));
        assert!(!inside(MISPLACED.bounds.unwrap(), RIGHT));
        assert!(inside(ON_RIGHT.bounds.unwrap(), RIGHT));
        // Off the bottom, over the top (a title bar above the display, as
        // winit's creation position left it), and empty either way.
        assert!(!inside(Rect::new(0.0, 100.0, 1512.0, 949.0), PANEL));
        assert!(!inside(Rect::new(1512.0, -32.0, 1512.0, 949.0), RIGHT));
        assert!(!inside(Rect::new(10.0, 10.0, 0.0, 10.0), PANEL));
        assert!(!inside(Rect::new(10.0, 10.0, 10.0, 0.0), PANEL));
    }

    #[test]
    fn a_window_on_the_seam_belongs_to_one_display() {
        // Flush with the seam from the left: the panel's, not the right's.
        let left = Rect::new(512.0, 33.0, 1000.0, 600.0);
        assert!(inside(left, PANEL));
        assert!(!inside(left, RIGHT));
        // Flush with the seam from the right: the right's only.
        let right = Rect::new(1512.0, 33.0, 1000.0, 600.0);
        assert!(inside(right, RIGHT));
        assert!(!inside(right, PANEL));
        // Half a point across the seam: neither.
        let across = Rect::new(512.5, 33.0, 1000.0, 600.0);
        assert!(!inside(across, PANEL));
        assert!(!inside(across, RIGHT));
    }

    #[test]
    fn rate_inside_and_outside_five_percent() {
        assert!(rate_within(120.0, 120.0));
        assert!(rate_within(114.0, 120.0));
        assert!(rate_within(126.0, 120.0));
        assert!(!rate_within(113.9, 120.0));
        assert!(!rate_within(126.1, 120.0));
        // The panel's link rate on runs named for the 165 Hz and the 75 Hz
        // display.
        assert!(!rate_within(120.0, 165.0));
        assert!(!rate_within(120.0, 75.0));
        assert!(!rate_within(120.0, 0.0));
    }

    #[test]
    fn the_link_rate_is_the_median_native_period() {
        // A 165 Hz display's link: 6.057667 ms.
        let (hz, ticks) = link_rate_hz([6_057_667; 50]);
        assert_eq!(ticks, 50);
        assert!((hz.unwrap() - 165.08).abs() < 0.01, "{hz:?}");
        // Zero periods (a tick with no period) are not read; none at all
        // gives no rate.
        assert_eq!(link_rate_hz([0, 0]), (None, 0));
        assert_eq!(display_rate_hz(Some(165_000)), Some(165.0));
        assert_eq!(display_rate_hz(Some(0)), None);
        assert_eq!(display_rate_hz(None), None);
    }

    #[test]
    fn a_variable_rate_panel_is_judged_at_its_usual_period() {
        // A link whose period reads 60 Hz now and then (kui-frame holds
        // the native period at the display's maximum today, so this tests
        // the median's guard): the median is still 120 Hz, and passes.
        let periods = (0..100).map(|i| if i % 4 == 0 { 16_666_667 } else { 8_333_333 });
        let (hz, _) = link_rate_hz(periods);
        assert!(rate_within(hz.unwrap(), 120.0));
        // Mostly at 60 Hz: refused against the mode's 120 Hz.
        let periods = (0..100).map(|i| if i % 4 == 0 { 8_333_333 } else { 16_666_667 });
        let (hz, _) = link_rate_hz(periods);
        assert!(!rate_within(hz.unwrap(), 120.0));
    }

    #[test]
    fn the_glass_rate_is_recorded_from_the_median_interval() {
        // 120 Hz with a missed refresh every tenth frame.
        let mut at = 0_u64;
        let presented: Vec<u64> = (0..200)
            .map(|i| {
                at += if i % 10 == 9 { 16_666_667 } else { 8_333_333 };
                at
            })
            .collect();
        let hz = median_interval_hz(presented).unwrap();
        assert!((hz - 120.0).abs() < 0.01, "{hz}");
        assert_eq!(median_interval_hz([5]), None);
    }

    #[test]
    fn verdict_keeps_a_run_on_its_display() {
        let check = rate(Some(165.0), Some(165.08));
        assert_eq!(verdict(2, Some(RIGHT), ON_RIGHT, &check), None);
    }

    #[test]
    fn verdict_refuses_each_failure_with_its_reason() {
        let good = rate(Some(165.0), Some(165.08));
        let refused = |display, window, check: &RateCheck| {
            verdict(2, display, window, check).unwrap_or_default()
        };
        assert!(refused(None, ON_RIGHT, &good).contains("bounds could not be read"));
        let never = WindowRead::default();
        assert!(refused(Some(RIGHT), never, &good).contains("never reported visible"));
        let unknown = WindowRead {
            bounds: None,
            ..ON_RIGHT
        };
        assert!(refused(Some(RIGHT), unknown, &good).contains("no bounds"));
        let hidden = WindowRead {
            onscreen: false,
            ..ON_RIGHT
        };
        assert!(refused(Some(RIGHT), hidden, &good).contains("not on screen"));
        let off = refused(Some(RIGHT), MISPLACED, &good);
        assert!(off.contains("is not inside display 2"), "{off}");
        // On the right display by its bounds, but the link runs at the
        // panel's rate.
        let panel = refused(Some(RIGHT), ON_RIGHT, &rate(Some(165.0), Some(120.0)));
        assert!(panel.contains("120.0 Hz"), "{panel}");
        let no_rate = refused(Some(RIGHT), ON_RIGHT, &rate(None, Some(165.0)));
        assert!(no_rate.contains("no refresh rate"), "{no_rate}");
        let no_ticks = refused(Some(RIGHT), ON_RIGHT, &rate(Some(165.0), None));
        assert!(no_ticks.contains("no display-link tick"), "{no_ticks}");
    }

    #[test]
    fn verdict_names_every_failed_rule_in_one_line() {
        // A misplaced run: outside the named display, and its link at the
        // panel's rate.
        let both = verdict(2, Some(RIGHT), MISPLACED, &rate(Some(165.0), Some(120.0))).unwrap();
        assert!(both.contains("is not inside display 2"), "{both}");
        assert!(both.contains("refreshes at 120.0 Hz"), "{both}");
        assert!(!both.contains('\n'), "{both}");
    }
}
