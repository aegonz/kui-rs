//! Window identity, its display, its presentation, the OS color scheme
//! and the OS input settings its handlers read ([`input_preferences`]).
//!
//! Also the window's placement ([`placement`]: the screens, its frame,
//! and the notifications that tell its restore frame), the title-bar
//! area KUI draws ([`title_bar`]: a drag there moves the window), the system's
//! chrome over a full-screen window and (macOS) the text
//! view that routes the window's keys through the text system, with the
//! wake the UI thread reaches it by, and the rules by which that view
//! answers the menu bar ([`menu_actions`]).

pub mod color_scheme;
pub mod display_info;
pub mod full_screen_chrome;
pub mod id;
pub mod input_preferences;
#[cfg(target_os = "macos")]
pub mod main_wake;
pub mod menu_actions;
pub mod placement;
pub mod presentation;
#[cfg(target_os = "macos")]
pub mod secure_input;
#[cfg(target_os = "macos")]
pub mod text_view;
pub mod title_bar;

/// The text view is macOS's: elsewhere a window has none, and its keys
/// take winit's own path.
#[cfg(not(target_os = "macos"))]
pub mod text_view {
    use std::sync::Arc;

    use crate::app::ime_slot::{ImeSlot, ImeWake};
    use crate::input::{KeyNotes, TextEntry, TextFrom, TextInputEvent};

    /// No text view: none can be made.
    pub enum TextView {}

    /// An installed text view.
    pub type TextViewRef = Box<TextView>;

    /// What a text view needs from the app that owns its window.
    pub trait TextHost {
        /// Make the window's owed host calls; the number of the last
        /// clipboard write the host has taken.
        fn make_calls(&self) -> u32;
        /// Number `input`, send it down the window's channel, and return
        /// its number.
        fn send(&self, input: TextInputEvent, from: TextFrom) -> TextEntry;
        /// Send `command` down the window's channel, with a Paste's text
        /// and mark, and whether a key repeat raised it, stamped with the
        /// time of the key-down that raised it.
        fn command(
            &self,
            command: kui_types::Command,
            text: String,
            seen: u32,
            repeat: bool,
            key: Option<crate::input::KeyTime>,
        );
        /// The text on the pasteboard, for a Paste.
        fn read_clipboard(&self) -> Option<String>;
    }

    impl TextView {
        /// None: no text view here.
        pub fn install(
            _window: &winit::window::Window,
            _notes: KeyNotes,
            _host: Box<dyn TextHost>,
            _slot: ImeSlot,
        ) -> Option<TextViewRef> {
            None
        }

        /// Unreachable: no text view exists.
        pub fn sync(&self) {
            match *self {}
        }

        /// Unreachable: no text view exists.
        pub fn ime_wake(&self) -> Arc<dyn ImeWake> {
            match *self {}
        }

        /// Unreachable: no text view exists.
        pub fn window_moved(&self) {
            match *self {}
        }

        /// Unreachable: no text view exists.
        pub fn shut(&self) {
            match *self {}
        }

        /// Unreachable: no text view exists.
        pub fn focus_changed(&self, _focused: bool) {
            match *self {}
        }

        /// Unreachable: no text view exists.
        pub fn layers_in_order(&self) -> bool {
            match *self {}
        }
    }
}

pub use color_scheme::{
    SystemAppearance, SystemColorScheme, SystemPreferencesObserver, system_low_power,
    system_reduce_motion,
};
pub use full_screen_chrome::{ChromeCounts, FullScreenChrome};
pub use id::WindowId;
pub use input_preferences::{InputPreferences, ScrollTrackJumpsObserver};
pub use presentation::WindowPresentation;
