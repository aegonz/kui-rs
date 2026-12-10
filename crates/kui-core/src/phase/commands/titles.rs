//! A window's run-time menu titles: Undo's and Redo's action names and
//! enabled bits, and the bar's retitled items' titles
//! ([`Item::retitled`](kui_types::Item::retitled)), each entry with its
//! own stamp.
//!
//! They live in the window's app box ([`WindowApp`]), made at the first
//! title write and kept for the window's life. A write that changes an
//! entry gives it the window's next stamp and marks it; the window hands
//! the marked entries to its host at the end of the step
//! ([`Phases::take_menu_titles`](super::super::Phases::take_menu_titles)),
//! with no wake: the menu reads them as it opens. The host keeps, per
//! entry, the stamp it last showed, so it retitles only the entries whose
//! stamp moved.

use kui_types::{CommandIndex, MenuText};

/// The window's app-level state, behind one box in its menu words
/// (`CommandBits`): its run-time menu titles. Made at the first write that
/// needs it and kept for the window's life, so a window allocates it at
/// most once.
#[derive(Debug, Default)]
pub(crate) struct WindowApp {
    /// The run-time menu titles.
    pub(super) titles: TitleSet,
}

/// One run-time title: its text and the stamp of the write that set it (0
/// before any).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct TitleEntry {
    text: MenuText,
    stamp: u32,
}

/// Undo's and Redo's action names and enabled bits, and each retitled
/// item's title, by entry ([`CommandIndex::TITLES`]), with the entries that
/// changed since the window last took them.
#[derive(Debug, Default)]
pub(crate) struct TitleSet {
    entries: [TitleEntry; CommandIndex::TITLES],
    /// Bit 0: Undo is enabled; bit 1: Redo is.
    edit: u8,
    /// Bit `i`: entry `i` changed since the last take.
    changed: u32,
    /// The last stamp a write took.
    stamp: u32,
}

/// Undo's enabled bit in [`TitleSet::edit`]'s byte.
pub(crate) const UNDO_ON: u8 = 1;
/// Redo's.
pub(crate) const REDO_ON: u8 = 1 << 1;

impl TitleSet {
    /// Set entry `entry` to `text`: the next stamp and a mark, unless it
    /// holds `text` already. Whether it changed.
    pub(super) fn set(&mut self, entry: usize, text: MenuText) -> bool {
        let slot = &mut self.entries[entry];
        if slot.text == text {
            return false;
        }
        // 0 is "never written", so the stamps skip it as they wrap.
        self.stamp = self.stamp.wrapping_add(1).max(1);
        *slot = TitleEntry {
            text,
            stamp: self.stamp,
        };
        self.changed |= 1 << entry;
        true
    }

    /// Set the Edit pair's enabled bits and action names: `None` greys the
    /// item (its name then shows as plain "Undo" or "Redo"). Whether
    /// anything changed.
    pub(super) fn set_edit(&mut self, undo: Option<MenuText>, redo: Option<MenuText>) -> bool {
        let edit =
            if undo.is_some() { UNDO_ON } else { 0 } | if redo.is_some() { REDO_ON } else { 0 };
        let bits = std::mem::replace(&mut self.edit, edit) != edit;
        let undo = self.set(CommandIndex::UNDO_TITLE, undo.unwrap_or(MenuText::EMPTY));
        let redo = self.set(CommandIndex::REDO_TITLE, redo.unwrap_or(MenuText::EMPTY));
        bits | undo | redo
    }

    /// Take the marks: the Edit pair's enabled bits and the changed
    /// entries' mask, which the marks no longer hold.
    pub(super) fn take(&mut self) -> (u8, u32) {
        (self.edit, std::mem::take(&mut self.changed))
    }

    /// The entries `mask` marks, in entry order: each entry, its text and
    /// its stamp.
    pub(super) fn entries(&self, mask: u32) -> impl Iterator<Item = (usize, MenuText, u32)> + '_ {
        self.entries
            .iter()
            .enumerate()
            .filter(move |&(entry, _)| mask >> entry & 1 == 1)
            .map(|(entry, title)| (entry, title.text, title.stamp))
    }
}

#[cfg(test)]
mod tests {
    use kui_types::{CommandIndex, MenuText};

    use super::TitleSet;

    /// The stamps skip 0, an entry's "never written", as they wrap.
    #[test]
    fn stamps_skip_zero_as_they_wrap() {
        let mut set = TitleSet {
            stamp: u32::MAX,
            ..TitleSet::default()
        };
        let moved = MenuText::from_static("Move");
        assert!(set.set(CommandIndex::UNDO_TITLE, moved));
        let (_, mask) = set.take();
        let taken: Vec<_> = set.entries(mask).collect();
        assert_eq!(taken, [(CommandIndex::UNDO_TITLE, moved, 1)]);
    }
}
