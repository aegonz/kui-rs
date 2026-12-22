//! KUI's own words, for KUI's crates: what KUI itself shows to the person
//! who uses an app. The menu bar's so far; its "Undo Move" is AppKit's on
//! macOS and joins these with KUI's languages.
//!
//! One file, so that all of them can be read, and later translated, in one
//! place. An app's own words are the app's. Words that only an app's author
//! reads (a build error, a panic, a log line) are not here: they stay where
//! they are raised.

use crate::{Phrase, plain};

/// The Edit menu.
pub const EDIT: Phrase = plain("Edit");
/// The Window menu.
pub const WINDOW: Phrase = plain("Window");

/// The app menu's Services.
pub const SERVICES: Phrase = plain("Services");
/// The app menu's item that hides the other apps.
pub const HIDE_OTHERS: Phrase = plain("Hide Others");
/// The app menu's item that shows every app again.
pub const SHOW_ALL: Phrase = plain("Show All");

/// Edit's Undo, with no name of what it undoes.
pub const UNDO: Phrase = plain("Undo");
/// Edit's Redo, with no name of what it redoes.
pub const REDO: Phrase = plain("Redo");
/// Edit's Cut.
pub const CUT: Phrase = plain("Cut");
/// Edit's Copy.
pub const COPY: Phrase = plain("Copy");
/// Edit's Paste.
pub const PASTE: Phrase = plain("Paste");
/// Edit's Select All.
pub const SELECT_ALL: Phrase = plain("Select All");

/// Window's Minimize.
pub const MINIMIZE: Phrase = plain("Minimize");
/// Window's Zoom.
pub const ZOOM: Phrase = plain("Zoom");
/// Window's Close.
pub const CLOSE: Phrase = plain("Close");
/// Window's item that brings all of the app's windows to the front.
pub const BRING_ALL_TO_FRONT: Phrase = plain("Bring All to Front");

/// The app menu's About, for the app called `app`.
#[must_use]
pub fn about(app: &str) -> String {
    format!("About {app}")
}

/// The app menu's Hide, for the app called `app`.
#[must_use]
pub fn hide(app: &str) -> String {
    format!("Hide {app}")
}

/// The app menu's Quit, for the app called `app`.
#[must_use]
pub fn quit(app: &str) -> String {
    format!("Quit {app}")
}
