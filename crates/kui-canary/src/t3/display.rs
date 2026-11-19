//! Which display a windowed run opens on (`kui-canary t3 --display <id|uuid>`).
//!
//! A display is named by its system id (`CGDirectDisplayID`) or its UUID,
//! as `kui-canary list` prints them; never by its name, which two displays
//! can share. The run reads the active displays
//! (`kui::window::active_displays`, read-only queries that need no window),
//! refuses a display that is not active, and places the windows on its
//! visible frame (no menu bar, no Dock): one centred, two side by side when
//! both fit, otherwise the second offset from the first. A window too large
//! for that frame, title bar included, is shrunk so the whole window fits
//! inside it. Nothing here changes a
//! system setting: the main display stays the main display, and only the
//! new windows' positions are chosen.

use std::fmt;
use std::str::FromStr;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

/// A rectangle in global logical points: the main display's top-left is
/// the origin, y grows down.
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

/// One active display, as plain data: what placing a window needs. The
/// runner fills it from the framework's display list, so this module
/// depends on no framework type.
#[derive(Clone, Debug, PartialEq)]
pub struct ActiveDisplay {
    /// The system id (`CGDirectDisplayID`).
    pub id: u32,
    /// The display's UUID; `None` when the system gives none.
    pub uuid: Option<String>,
    /// Its localized name, where read.
    pub name: Option<String>,
    /// Whether it is the built-in panel.
    pub built_in: bool,
    /// Whether it is the main display.
    pub main: bool,
    /// Its whole frame.
    pub bounds: DisplayBounds,
    /// Its visible frame, without the menu bar and the Dock, where read.
    pub visible: Option<DisplayBounds>,
    /// The current mode's refresh rate, in mHz.
    pub refresh_millihertz: Option<u32>,
}

/// How far the second window sits from the first, right and down, when the
/// two do not fit side by side, in logical points.
pub const SECOND_WINDOW_OFFSET: f64 = 48.0;

/// The display `--display` names.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisplayChoice {
    /// Its system id.
    Id(u32),
    /// Its UUID, upper-case as `CFUUIDCreateString` formats it.
    Uuid(String),
}

impl DisplayChoice {
    /// Whether the display with `id` and `uuid` is the one named.
    pub fn names(&self, id: u32, uuid: Option<&str>) -> bool {
        match self {
            Self::Id(wanted) => *wanted == id,
            Self::Uuid(wanted) => uuid == Some(wanted.as_str()),
        }
    }
}

impl FromStr for DisplayChoice {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        if let Ok(id) = text.parse::<u32>() {
            return Ok(Self::Id(id));
        }
        let groups: Vec<&str> = text.split('-').collect();
        let lengths: Vec<usize> = groups.iter().map(|group| group.len()).collect();
        if lengths == [8, 4, 4, 4, 12]
            && groups
                .iter()
                .all(|group| group.chars().all(|c| c.is_ascii_hexdigit()))
        {
            return Ok(Self::Uuid(text.to_ascii_uppercase()));
        }
        bail!("display `{text}` is neither a display id nor a display UUID (see `kui-canary list`)")
    }
}

impl fmt::Display for DisplayChoice {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Id(id) => write!(formatter, "{id}"),
            Self::Uuid(uuid) => formatter.write_str(uuid),
        }
    }
}

/// One display as a listing prints it: id, UUID, name and what kind.
pub fn describe(display: &ActiveDisplay) -> String {
    format!(
        "{} {} \"{}\"{}{}",
        display.id,
        display.uuid.as_deref().unwrap_or("(no uuid)"),
        display.name.as_deref().unwrap_or("?"),
        if display.built_in { " (built-in)" } else { "" },
        if display.main { " (main)" } else { "" }
    )
}

/// Where the run's windows open.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayPlacement {
    /// The display.
    pub display: ActiveDisplay,
    /// Each window's frame top-left, in global logical points (the main
    /// display's top-left is the origin, y grows down), in the order the
    /// frames were given.
    pub positions: Vec<(i32, i32)>,
    /// Each window's outer frame as placed: the frame given, shrunk where
    /// it does not fit inside the display's visible frame.
    pub frames: Vec<(f64, f64)>,
}

impl DisplayPlacement {
    /// Whether any window was made smaller than it asked to be.
    pub fn clamped(&self, asked: &[(f64, f64)]) -> bool {
        self.frames
            .iter()
            .zip(asked)
            .any(|(placed, asked)| placed != asked)
    }
}

/// Place windows whose outer frames (title bars included) are `frames`
/// logical points on the display `choice` names.
///
/// A window too large for the display's visible frame is shrunk so the
/// whole window, title bar included, stays inside it: on that display,
/// below the menu bar and clear of the Dock; [`DisplayPlacement::frames`]
/// says by how much. (The system's own constraint is not the same: it
/// shortens a window taller than the screen and leaves its width.) Two windows that do not fit side by side are offset, the
/// second clamped so both stay inside the visible frame. Fails when the
/// display is not active or has no visible frame listed.
pub fn place_on_display(
    displays: &[ActiveDisplay],
    choice: &DisplayChoice,
    frames: &[(f64, f64)],
) -> Result<DisplayPlacement> {
    let Some(display) = displays
        .iter()
        .find(|display| choice.names(display.id, display.uuid.as_deref()))
        .cloned()
    else {
        let active: Vec<String> = displays.iter().map(describe).collect();
        bail!(
            "display {choice} is not active; active displays: {}",
            if active.is_empty() {
                "none listed".to_owned()
            } else {
                active.join(", ")
            }
        );
    };
    let Some(area) = display.visible else {
        bail!(
            "display {} lists no visible frame (read off the main thread)",
            display.id
        );
    };
    let clamp = |size: (f64, f64), room: (f64, f64)| (size.0.min(room.0), size.1.min(room.1));
    let room = (area.width, area.height);
    let (positions, placed) = match *frames {
        [one] => {
            let one = clamp(one, room);
            (vec![centred(area, one)], vec![one])
        }
        [first, second] => {
            let beside = (first.0 + second.0, first.1.max(second.1));
            if beside.0 <= area.width && beside.1 <= area.height {
                let (x, _) = centred(area, beside);
                let (_, first_y) = centred(area, first);
                let (_, second_y) = centred(area, second);
                (
                    vec![(x, first_y), (x + first.0 as i32, second_y)],
                    vec![first, second],
                )
            } else {
                let first = clamp(first, room);
                let second = clamp(
                    second,
                    (
                        area.width - SECOND_WINDOW_OFFSET,
                        area.height - SECOND_WINDOW_OFFSET,
                    ),
                );
                let offset = (
                    first.0.max(second.0 + SECOND_WINDOW_OFFSET),
                    first.1.max(second.1 + SECOND_WINDOW_OFFSET),
                );
                let (x, y) = centred(area, offset);
                let step = SECOND_WINDOW_OFFSET as i32;
                (vec![(x, y), (x + step, y + step)], vec![first, second])
            }
        }
        _ => bail!("a run places one or two windows, not {}", frames.len()),
    };
    Ok(DisplayPlacement {
        display,
        positions,
        frames: placed,
    })
}

fn centred(area: DisplayBounds, size: (f64, f64)) -> (i32, i32) {
    let x = area.x + ((area.width - size.0) / 2.0).floor();
    let y = area.y + ((area.height - size.1) / 2.0).floor();
    (x as i32, y as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANEL_UUID: &str = "37D8832A-2D66-02CA-B9F7-8F30A301B230";

    /// The owner's rig: the built-in panel (main, a 33 pt menu bar) and the
    /// DELL to its right.
    fn rig() -> Vec<ActiveDisplay> {
        vec![
            ActiveDisplay {
                id: 1,
                uuid: Some(PANEL_UUID.to_owned()),
                name: Some("Built-in Retina Display".to_owned()),
                built_in: true,
                main: true,
                bounds: DisplayBounds {
                    x: 0.0,
                    y: 0.0,
                    width: 1512.0,
                    height: 982.0,
                },
                visible: Some(DisplayBounds {
                    x: 0.0,
                    y: 33.0,
                    width: 1512.0,
                    height: 949.0,
                }),
                refresh_millihertz: Some(120_000),
            },
            ActiveDisplay {
                id: 2,
                uuid: None,
                name: Some("DELL".to_owned()),
                built_in: false,
                main: false,
                bounds: DisplayBounds {
                    x: 1512.0,
                    y: -300.0,
                    width: 2560.0,
                    height: 1440.0,
                },
                visible: Some(DisplayBounds {
                    x: 1512.0,
                    y: -300.0,
                    width: 2560.0,
                    height: 1440.0,
                }),
                refresh_millihertz: Some(165_000),
            },
        ]
    }

    #[test]
    fn a_display_is_named_by_its_id_or_its_uuid() {
        assert_eq!("2".parse::<DisplayChoice>().unwrap(), DisplayChoice::Id(2));
        let uuid: DisplayChoice = PANEL_UUID.to_ascii_lowercase().parse().unwrap();
        assert_eq!(uuid, DisplayChoice::Uuid(PANEL_UUID.to_owned()));
        let placement = place_on_display(&rig(), &uuid, &[(1200.0, 828.0)]).expect("the panel");
        assert_eq!(placement.display.id, 1);
        let error = "DELL".parse::<DisplayChoice>().expect_err("a name");
        assert!(error.to_string().contains("neither"), "{error}");
    }

    #[test]
    fn the_window_is_centred_on_the_visible_frame() {
        let placement =
            place_on_display(&rig(), &DisplayChoice::Id(2), &[(1200.0, 800.0)]).expect("the DELL");
        assert_eq!(placement.display.id, 2);
        assert_eq!(placement.positions, [(1512 + 680, -300 + 320)]);
        let panel =
            place_on_display(&rig(), &DisplayChoice::Id(1), &[(1200.0, 828.0)]).expect("panel");
        assert_eq!(panel.positions, [(156, 33 + 60)], "below the menu bar");
    }

    #[test]
    fn an_inactive_display_is_refused_with_the_active_ones() {
        let error = place_on_display(&rig(), &DisplayChoice::Id(3), &[(800.0, 600.0)])
            .expect_err("no display 3");
        let text = error.to_string();
        assert!(text.contains("display 3 is not active"), "{text}");
        assert!(
            text.contains(&format!(
                "1 {PANEL_UUID} \"Built-in Retina Display\" (built-in) (main)"
            )),
            "{text}"
        );
        let none = place_on_display(&[], &DisplayChoice::Id(1), &[(800.0, 600.0)])
            .expect_err("nothing listed");
        assert!(none.to_string().contains("none listed"), "{none}");
    }

    /// The title bar counts: a window whose content fits the visible frame
    /// but whose frame does not is shrunk to fit it and placed at the
    /// visible frame's top-left.
    #[test]
    fn a_window_taller_than_the_visible_frame_is_clamped() {
        let panel = DisplayChoice::Id(1);
        // The full 982 pt panel would fit; the visible 949 pt does not.
        let asked = [(1200.0, 960.0)];
        let tall = place_on_display(&rig(), &panel, &asked).expect("clamped, not refused");
        assert_eq!(tall.frames, [(1200.0, 949.0)]);
        assert_eq!(tall.positions, [(156, 33)], "below the menu bar");
        assert!(tall.clamped(&asked));
        let wide = place_on_display(&rig(), &panel, &[(1600.0, 1000.0)]).expect("clamped");
        assert_eq!(wide.frames, [(1512.0, 949.0)]);
        assert_eq!(wide.positions, [(0, 33)]);
        let exact = [(1512.0, 949.0)];
        let fit = place_on_display(&rig(), &panel, &exact).expect("an exact fit is placed");
        assert_eq!(fit.frames, exact);
        assert!(!fit.clamped(&exact), "an exact fit is not clamped");
        let mut unread = rig();
        unread[0].visible = None;
        assert!(place_on_display(&unread, &panel, &[(800.0, 600.0)]).is_err());
    }

    #[test]
    fn two_windows_go_side_by_side_when_both_fit_and_offset_otherwise() {
        let beside = place_on_display(
            &rig(),
            &DisplayChoice::Id(2),
            &[(1200.0, 828.0), (1200.0, 828.0)],
        )
        .expect("side by side on the DELL");
        assert_eq!(beside.positions, [(1592, 6), (2792, 6)]);
        let offset = place_on_display(
            &rig(),
            &DisplayChoice::Id(1),
            &[(1200.0, 828.0), (1000.0, 700.0)],
        )
        .expect("offset on the panel");
        assert_eq!(offset.positions, [(156, 93), (204, 141)]);
        assert_eq!(offset.frames, [(1200.0, 828.0), (1000.0, 700.0)]);
        let clamped = place_on_display(
            &rig(),
            &DisplayChoice::Id(1),
            &[(1200.0, 920.0), (1200.0, 920.0)],
        )
        .expect("the second window is clamped, not refused");
        assert_eq!(clamped.frames, [(1200.0, 920.0), (1200.0, 901.0)]);
        assert_eq!(clamped.positions, [(132, 33), (180, 81)]);
    }
}
