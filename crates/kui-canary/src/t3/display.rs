//! Which display a windowed run opens on (`kui-canary t3 --display <id>`).
//!
//! The id is the system's display id (`CGDirectDisplayID`), as
//! `proto-series displays` prints it. The run reads the active displays
//! (`kui::window::active_displays`, read-only CoreGraphics queries that
//! need no window), refuses an id that is not active or a display the
//! scene's window does not fit, and centres the window on the display.
//! Nothing here changes a system setting: the main display stays the main
//! display, and only the new window's position is chosen.

use anyhow::{Result, bail};
use kui::window::ActiveDisplay;

/// Where the run's window opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayPlacement {
    /// The display.
    pub display: ActiveDisplay,
    /// The window's top-left, in global logical points (the main display's
    /// top-left is the origin, y grows down).
    pub position: (i32, i32),
}

/// Centre a `size` window (logical points) on display `id` of `displays`.
///
/// Fails when `id` is not active, or when the window does not fit the
/// display: a window cut by the display's edge, or one spilling onto a
/// neighbour, would not measure that display alone.
pub fn place_on_display(
    displays: &[ActiveDisplay],
    id: u32,
    size: (u32, u32),
) -> Result<DisplayPlacement> {
    let Some(display) = displays.iter().find(|display| display.id == id).copied() else {
        let active: Vec<String> = displays
            .iter()
            .map(|display| {
                format!(
                    "{}{}{}",
                    display.id,
                    if display.built_in { " (built-in)" } else { "" },
                    if display.main { " (main)" } else { "" }
                )
            })
            .collect();
        bail!(
            "display {id} is not active; active displays: {}",
            if active.is_empty() {
                "none listed".to_owned()
            } else {
                active.join(", ")
            }
        );
    };
    let (width, height) = (f64::from(size.0), f64::from(size.1));
    let bounds = display.bounds;
    if width > bounds.width || height > bounds.height {
        bail!(
            "the scene's {}x{} pt window does not fit display {id} ({}x{} pt)",
            size.0,
            size.1,
            bounds.width,
            bounds.height
        );
    }
    let x = bounds.x + ((bounds.width - width) / 2.0).floor();
    let y = bounds.y + ((bounds.height - height) / 2.0).floor();
    Ok(DisplayPlacement {
        display,
        position: (x as i32, y as i32),
    })
}

/// The main display: where a window opens when the run names none.
pub fn main_display(displays: &[ActiveDisplay]) -> Option<ActiveDisplay> {
    displays.iter().find(|display| display.main).copied()
}

#[cfg(test)]
mod tests {
    use kui::window::DisplayBounds;

    use super::*;

    /// The owner's rig as `proto-series displays` read it on 2026-11-18:
    /// the built-in panel (main) and the DELL to its right.
    fn rig() -> Vec<ActiveDisplay> {
        vec![
            ActiveDisplay {
                id: 1,
                built_in: true,
                main: true,
                bounds: DisplayBounds {
                    x: 0.0,
                    y: 0.0,
                    width: 1512.0,
                    height: 982.0,
                },
                refresh_millihertz: Some(120_000),
            },
            ActiveDisplay {
                id: 2,
                built_in: false,
                main: false,
                bounds: DisplayBounds {
                    x: 1512.0,
                    y: -300.0,
                    width: 2560.0,
                    height: 1440.0,
                },
                refresh_millihertz: Some(165_000),
            },
        ]
    }

    #[test]
    fn the_window_is_centred_on_the_chosen_display() {
        let placement = place_on_display(&rig(), 2, (1200, 800)).expect("the DELL");
        assert_eq!(placement.display.id, 2);
        assert_eq!(placement.position, (1512 + 680, -300 + 320));
        let builtin = place_on_display(&rig(), 1, (1200, 800)).expect("the panel");
        assert_eq!(builtin.position, (156, 91));
    }

    #[test]
    fn an_inactive_display_is_refused_with_the_active_ones() {
        let error = place_on_display(&rig(), 3, (800, 600)).expect_err("no display 3");
        let text = error.to_string();
        assert!(text.contains("display 3 is not active"), "{text}");
        assert!(text.contains("1 (built-in) (main), 2"), "{text}");
        let none = place_on_display(&[], 1, (800, 600)).expect_err("nothing listed");
        assert!(none.to_string().contains("none listed"), "{none}");
    }

    #[test]
    fn a_window_larger_than_the_display_is_refused() {
        let error = place_on_display(&rig(), 1, (1600, 900)).expect_err("too wide");
        assert!(
            error.to_string().contains("does not fit display 1"),
            "{error}"
        );
        place_on_display(&rig(), 1, (1512, 982)).expect("an exact fit is placed");
    }

    #[test]
    fn the_main_display_is_the_default() {
        assert_eq!(main_display(&rig()).map(|display| display.id), Some(1));
        assert_eq!(main_display(&[]), None);
    }
}
