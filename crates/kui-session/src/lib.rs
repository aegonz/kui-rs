//! kui-session: where a KUI app's windows were, and what their views
//! showed, kept across runs in one kui-persist store, `session.json`, in
//! KUI's own subfolder of the app's data folder.
//!
//! The session is keyed by window role (`"main"` for an app's one window),
//! so a build that opens one window keeps the entries of roles it does not
//! open, and a build with more windows needs no migration:
//!
//! ```json
//! {
//!   "order": ["main"],
//!   "windows": {
//!     "main": {
//!       "epoch": 0,
//!       "placements": { "last": "…", "sets": { "…": { "display": { … }, "frame": { … },
//!                                                    "restore": { … }, "state": "normal" } } },
//!       "remember": { "ledger.split": 0.28, "ledger.list": { "row": 1200, "within": 3.5 } }
//!     }
//!   }
//! }
//! ```
//!
//! # Placement
//!
//! A window's placement is kept per *display set*, the displays connected
//! when it was recorded ([`DisplaySetKey`]): at most four sets, the newest
//! kept, so a laptop that undocks and docks again puts the window back on
//! its external display. A placement ([`SavedPlacement`]) holds the
//! window's outer frame in points, relative to its display's visible frame
//! (below the menu bar, beside the Dock), y down; the normal frame behind a
//! zoom or full screen; the window's state; and what identifies the
//! display. [`resolve`] matches it against the displays connected at
//! launch ([`ScreenFacts`]), never by index and never by the system's
//! display number, and fits the frame to the display it finds. The Space
//! a window was on is not kept, and a tiled window comes back as a plain
//! frame.
//!
//! # Loading
//!
//! The session loads entry by entry: a window, a display set, a role in
//! the order or a remembered value that does not parse is skipped, never
//! the whole file. Fields this build does not know are kept and written
//! back, at every level but a rectangle's or a size's; a window state this
//! build does not know reads as normal.
//!
//! # A launch that dies while restoring
//!
//! [`open`] makes a marker, `session.restoring`, which the app layer
//! removes ([`LaunchMarker::finish`]) once the window's first frame has
//! presented with its restored state. A launch that finds the marker
//! still there knows the last one died while restoring: it sets that
//! session aside and starts from the defaults, so a saved state that
//! crashes the app costs one launch, not every launch. The app layer also
//! finishes the marker on an exit before that frame, or the next launch
//! starts from the defaults.
//!
//! The crate touches no window and runs no thread of its own: the app
//! layer reads the displays, applies the placement, and hands changes to
//! the session store, whose saves run on kui-persist's save thread.

#![deny(unsafe_code)]

mod file;
mod launch;
mod placement;

#[cfg(test)]
mod tests;

pub use file::{SessionFile, WindowSession};
pub use launch::{LastLaunch, LaunchMarker, MARKER, Session, open};
pub use placement::{
    DisplaySetKey, Matched, Placements, Rect, Resolved, SavedDisplay, SavedPlacement, ScreenFacts,
    Size, WindowState, resolve,
};

/// A window's session settings: the role it is saved under, and the
/// app's epoch for its remembered values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionOptions {
    /// The window's role in the session: `"main"` by default.
    pub role: String,
    /// Bumped by the app when it changes what a remembered key means:
    /// values saved under another epoch are dropped.
    pub epoch: u32,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            role: "main".to_owned(),
            epoch: 0,
        }
    }
}
