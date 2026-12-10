//! Window placement: what is saved per display set, and how a saved
//! placement is matched to the displays connected at launch.

use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::file::entries;

/// A rectangle in points, y down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl Rect {
    pub const fn size(self) -> Size {
        Size {
            w: self.w,
            h: self.h,
        }
    }

    const fn moved(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }

    fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.w.is_finite() && self.h.is_finite()
    }
}

/// A size in points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Size {
    pub w: f64,
    pub h: f64,
}

/// What the app layer reads of one connected display: at launch, and when a
/// window moves to another display.
#[derive(Clone, Debug, PartialEq)]
pub struct ScreenFacts {
    /// The display's UUID, when the system gives one.
    pub uuid: Option<String>,
    /// The vendor and model numbers the display reports (0 when unknown).
    pub vendor: u32,
    pub model: u32,
    /// The serial number the display reports; 0 when it reports none.
    pub serial: u32,
    /// The display's name, as the system shows it.
    pub name: String,
    /// Pixels per point.
    pub scale: f64,
    /// The visible frame (below the menu bar, beside the Dock), in global
    /// points, y down from the main display's top-left.
    pub visible: Rect,
    /// Whether this is the main display, the one with the menu bar.
    pub main: bool,
}

impl ScreenFacts {
    /// What names the display in a set's key: its UUID, else its vendor,
    /// model and serial, else its vendor, model and name.
    fn id(&self) -> String {
        match &self.uuid {
            Some(uuid) => format!("uuid:{uuid}"),
            None if self.serial != 0 => format!("{}:{}:{}", self.vendor, self.model, self.serial),
            None => format!("{}:{}:{}", self.vendor, self.model, self.name),
        }
    }
}

/// A key for a set of connected displays: the same displays give the same
/// key in any arrangement or order.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DisplaySetKey(String);

impl DisplaySetKey {
    pub fn of(screens: &[ScreenFacts]) -> Self {
        let mut ids: Vec<String> = screens.iter().map(ScreenFacts::id).collect();
        ids.sort_unstable();
        Self(ids.join(" + "))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for DisplaySetKey {
    fn from(key: String) -> Self {
        Self(key)
    }
}

/// The display a placement was saved on: what identifies it, and the size
/// of its visible frame then.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedDisplay {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
    #[serde(default)]
    pub vendor: u32,
    #[serde(default)]
    pub model: u32,
    #[serde(default)]
    pub serial: u32,
    #[serde(default)]
    pub name: String,
    pub scale: f64,
    pub visible: Size,
    /// Fields this build does not know, kept.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl From<&ScreenFacts> for SavedDisplay {
    fn from(screen: &ScreenFacts) -> Self {
        Self {
            uuid: screen.uuid.clone(),
            vendor: screen.vendor,
            model: screen.model,
            serial: screen.serial,
            name: screen.name.clone(),
            scale: screen.scale,
            visible: screen.visible.size(),
            extra: Map::new(),
        }
    }
}

/// How a window was shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowState {
    #[default]
    Normal,
    Zoomed,
    FullScreen,
    Minimized,
}

/// One window's placement on one display set.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SavedPlacement {
    pub display: SavedDisplay,
    /// The outer frame (title bar included), relative to the top-left of
    /// the display's visible frame: a moved Dock, a taller menu bar or a
    /// new arrangement of the displays keeps its place on its display.
    pub frame: Rect,
    /// The normal frame behind a zoom or full screen (the frame itself in
    /// the normal state), relative in the same way.
    pub restore: Rect,
    #[serde(default)]
    pub state: WindowState,
    /// Grows with each placement recorded for the window: the display set
    /// whose placement is oldest is the first dropped.
    #[serde(default)]
    pub used: u64,
    /// Fields this build does not know, kept.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl SavedPlacement {
    /// A window on `screen` with the global frames `frame` and `restore`.
    pub fn capture(screen: &ScreenFacts, frame: Rect, restore: Rect, state: WindowState) -> Self {
        let (dx, dy) = (-screen.visible.x, -screen.visible.y);
        Self {
            display: SavedDisplay::from(screen),
            frame: frame.moved(dx, dy),
            restore: restore.moved(dx, dy),
            state,
            used: 0,
            extra: Map::new(),
        }
    }
}

/// A window role's placements, one per display set.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Placements {
    /// The display set of the newest placement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last: Option<DisplaySetKey>,
    pub sets: BTreeMap<DisplaySetKey, SavedPlacement>,
    /// Fields this build does not know, kept.
    #[serde(flatten)]
    extra: Map<String, Value>,
}

impl Placements {
    /// The display sets kept per window role.
    pub const MAX_SETS: usize = 4;

    /// Records `placement` for the display set `key` as the newest; past
    /// [`Self::MAX_SETS`] sets, the one whose placement is oldest is
    /// dropped.
    pub fn record(&mut self, key: DisplaySetKey, mut placement: SavedPlacement) {
        placement.used = self
            .sets
            .values()
            .map(|p| p.used)
            .max()
            .map_or(1, |u| u + 1);
        self.sets.insert(key.clone(), placement);
        while self.sets.len() > Self::MAX_SETS {
            let oldest = self
                .sets
                .iter()
                .filter(|(set, _)| **set != key)
                .min_by_key(|(_, p)| p.used)
                .map(|(set, _)| set.clone());
            match oldest {
                Some(set) => self.sets.remove(&set),
                None => break,
            };
        }
        self.last = Some(key);
    }

    /// The placement for the display set `key`: the one saved for it, else
    /// the newest.
    pub fn for_set(&self, key: &DisplaySetKey) -> Option<&SavedPlacement> {
        self.sets
            .get(key)
            .or_else(|| self.last.as_ref().and_then(|last| self.sets.get(last)))
            .or_else(|| self.sets.values().max_by_key(|p| p.used))
    }
}

impl<'de> Deserialize<'de> for Placements {
    /// Entry by entry: a display set that does not parse is skipped.
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = Map::deserialize(deserializer)?;
        let last = map
            .remove("last")
            .and_then(|last| serde_json::from_value(last).ok());
        let sets = match map.remove("sets") {
            Some(Value::Object(sets)) => entries(sets),
            _ => BTreeMap::new(),
        };
        Ok(Self {
            last,
            sets,
            extra: map,
        })
    }
}

/// How the saved display was found among the connected ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Matched {
    /// The same UUID.
    Uuid,
    /// The same vendor, model and non-zero serial.
    Serial,
    /// The one connected display of the same vendor and model.
    Model,
    /// The one connected display of the same name.
    Name,
    /// None matched: the main display.
    Main,
}

/// Where a window opens: on `screens[screen]`, at global frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Resolved {
    pub screen: usize,
    pub frame: Rect,
    pub restore: Rect,
    pub state: WindowState,
    pub matched: Matched,
}

/// The height of a title bar, in points: a restored frame keeps it below
/// the top of the visible frame and above its bottom.
const TITLE_BAR: f64 = 28.0;
/// How much of a title bar's width a restored frame keeps on its display,
/// in points, so it can be grabbed.
const REACH: f64 = 40.0;

/// Where a window of the role opens on `screens`, from its placement for
/// that display set (else its newest), or `None` when it has none.
///
/// Its display is the connected one with the same UUID; else the same
/// vendor, model and non-zero serial; else the one display of the same
/// vendor and model, or of the same name; else the main display. Never an
/// index, and never the system's display number. On a display matched by
/// one of the first three rules whose visible frame kept its size, the
/// frame is restored as saved, only moved to keep its title bar reachable
/// (a window parked partly off an edge stays there). Otherwise it is
/// clamped inside the visible frame and shrunk to fit, never below
/// `min_size`. A changed scale keeps the frame in points.
pub fn resolve(
    placements: &Placements,
    screens: &[ScreenFacts],
    min_size: Size,
) -> Option<Resolved> {
    if screens.is_empty() {
        return None;
    }
    let saved = placements.for_set(&DisplaySetKey::of(screens))?;
    let (screen, matched) = match_display(&saved.display, screens);
    let visible = screens[screen].visible;
    let exact = matches!(matched, Matched::Uuid | Matched::Serial | Matched::Model)
        && saved.display.visible == visible.size();
    let place = |frame: Rect| {
        let frame = if exact && fits(frame, visible.size()) {
            constrain(frame, visible.size())
        } else {
            clamp(frame, visible.size(), min_size)
        };
        frame.moved(visible.x, visible.y)
    };
    Some(Resolved {
        screen,
        frame: place(saved.frame),
        restore: place(saved.restore),
        state: saved.state,
        matched,
    })
}

fn match_display(saved: &SavedDisplay, screens: &[ScreenFacts]) -> (usize, Matched) {
    let found = |rule: &dyn Fn(&ScreenFacts) -> bool| screens.iter().position(rule);
    let unique = |rule: &dyn Fn(&ScreenFacts) -> bool| {
        let mut matching = screens.iter().enumerate().filter(|(_, s)| rule(s));
        match (matching.next(), matching.next()) {
            (Some((i, _)), None) => Some(i),
            _ => None,
        }
    };
    if let Some(uuid) = &saved.uuid
        && let Some(i) = found(&|s| s.uuid.as_ref() == Some(uuid))
    {
        return (i, Matched::Uuid);
    }
    if saved.serial != 0
        && let Some(i) =
            found(&|s| (s.vendor, s.model, s.serial) == (saved.vendor, saved.model, saved.serial))
    {
        return (i, Matched::Serial);
    }
    if (saved.vendor, saved.model) != (0, 0)
        && let Some(i) = unique(&|s| (s.vendor, s.model) == (saved.vendor, saved.model))
    {
        return (i, Matched::Model);
    }
    if !saved.name.is_empty()
        && let Some(i) = unique(&|s| s.name == saved.name)
    {
        return (i, Matched::Name);
    }
    let main = screens.iter().position(|s| s.main).unwrap_or(0);
    (main, Matched::Main)
}

/// Whether `frame` is a frame a window could have on `area`: finite, and
/// no larger.
fn fits(frame: Rect, area: Size) -> bool {
    frame.is_finite() && frame.w > 0.0 && frame.h > 0.0 && frame.w <= area.w && frame.h <= area.h
}

/// `frame`, moved only as far as keeps its title bar reachable on `area`.
fn constrain(frame: Rect, area: Size) -> Rect {
    let left = REACH - frame.w;
    let x = frame.x.clamp(left, (area.w - REACH).max(left));
    let y = frame.y.clamp(0.0, (area.h - TITLE_BAR).max(0.0));
    Rect { x, y, ..frame }
}

/// `frame` inside `area`: shrunk to fit, never below `min`, then moved in.
fn clamp(frame: Rect, area: Size, min: Size) -> Rect {
    let side = |len: f64, room: f64, min: f64| {
        let len = if len.is_finite() && len > 0.0 {
            len
        } else {
            room
        };
        len.min(room).max(min)
    };
    let w = side(frame.w, area.w, min.w);
    let h = side(frame.h, area.h, min.h);
    let at = |pos: f64, len: f64, room: f64| {
        let pos = if pos.is_finite() { pos } else { 0.0 };
        pos.clamp(0.0, (room - len).max(0.0))
    };
    Rect {
        x: at(frame.x, w, area.w),
        y: at(frame.y, h, area.h),
        w,
        h,
    }
}
