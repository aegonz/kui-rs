//! The app's menu items a window enables, checks and retitles at run time:
//! one bit per gated item and one per checkable item of the window's bar
//! ([`Config::menu_bar`](super::Config::menu_bar)), by the item's place in
//! the bar's [`CommandIndex`](kui_types::CommandIndex), and a title per
//! retitled item, with Undo's and Redo's action names and enabled bits
//! (`titles`).
//!
//! The words and titles are written wherever the window's state is: a
//! handler or a setup through the [`Lease`], a `Props` body through its
//! [`PropsCx`], an ingest's apply through its [`Marks`]. A write that
//! changes a bit marks the words dirty, and the window hands them to its
//! host at the end of the step that wrote them
//! ([`Phases::take_command_words`]): a covered or hidden window too, which
//! builds no frame. The host's menu reads them when it opens and when it
//! matches a chord. A title that changes is handed over the same way
//! ([`Phases::take_menu_titles`]), and the menu reads it only as it opens.
//!
//! The bits and titles are per window, and the menu shows the key
//! window's: each window sets its own.
//!
//! The titles live in the window's app box (`WindowApp`), one allocation
//! made at the first title write, undo push or field report; a window that
//! makes none has no box. The box also holds the window's app undo hub
//! (`undo`). A step reads one inline byte to know whether anything in it
//! changed, and never the box when nothing did.

mod remember;
#[cfg(test)]
mod tests;
mod titles;
mod undo;

use kui_types::{CheckedBar, CommandId, MenuText};

use self::remember::RememberTable;
pub use self::remember::{RememberBatch, RememberChange, RememberHandOff};
use self::titles::TitleSet;
use self::undo::AppUndo;
use super::cx::{Marks, PropsCx};
use super::{Lease, Phases};

/// [`CommandBits::flags`]: a run-time title or the Edit pair's enabled
/// bits changed since the window last took them.
const TITLES: u8 = 1;
/// [`CommandBits::flags`]: the undo hub or the focused field's report
/// changed, or the focus moved, since the window last composed the Edit
/// menu from them ([`Phases::compose_edit_menu`]).
const UNDO: u8 = 1 << 1;
/// [`CommandBits::flags`]: edits the hub dropped wait to be freed at the
/// loop's end-of-iteration hand-off ([`Phases::free_undo_drops`]).
const DROPS: u8 = 1 << 2;
/// [`CommandBits::flags`]: the hub runs a group's undo or redo; it is out
/// of the box, and a push is refused.
const RUNNING: u8 = 1 << 3;
/// [`CommandBits::flags`]: a call was refused during this run and warned
/// of.
const WARNED: u8 = 1 << 4;
/// [`CommandBits::flags`]: a [`NodeFlags::MODAL`](crate::node::NodeFlags::MODAL)
/// root was mounted at the last compose of the Edit menu, so the next one
/// runs whatever changed: a modal root's mount, close or unmount moves no
/// mark of its own.
const SAW_MODAL: u8 = 1 << 5;
/// [`CommandBits::flags`]: a remembered value changed since the window
/// last took them ([`Phases::take_remembered`]).
const REMEMBER: u8 = 1 << 6;

/// The window's app-level state, behind one box in its menu words
/// (`CommandBits`): its run-time menu titles, its app undo hub and its
/// remembered values. Made at the first write that needs it and kept for
/// the window's life, so a window allocates it at most once.
#[derive(Debug, Default)]
pub(crate) struct WindowApp {
    /// The run-time menu titles.
    titles: TitleSet,
    /// The app undo hub, the window's undo sequence and the focused field's
    /// report.
    undo: AppUndo,
    /// The window's remembered values.
    remember: RememberTable,
}

/// A window's enabled and checked words.
#[derive(Debug)]
pub(crate) struct CommandBits {
    /// The bar whose index places each item's bit.
    bar: &'static CheckedBar,
    /// Bit `i`: the bar's gated item `i` is enabled. All set at first.
    enabled: u64,
    /// Bit `i`: the bar's checkable item `i` is checked. None at first.
    checked: u64,
    /// The window's app state: its run-time menu titles and its undo hub.
    /// Made at the first write that needs it, kept for the window's life.
    app: Option<Box<WindowApp>>,
    /// The dispatched input in progress, by its place in the window's
    /// count of them, or 0 outside any: the app undo hub's group key. Kept
    /// here, in the words' padding, so the size of `Phases` moves once,
    /// with the titles.
    input: u32,
    /// Changed since the window last took them. Set at first, so the
    /// window's first hand-over carries them whatever ran before it.
    dirty: bool,
    /// What the app box holds that changed since the window last took it
    /// ([`TITLES`], [`UNDO`], [`DROPS`], [`REMEMBER`]), the hub's state ([`RUNNING`],
    /// [`WARNED`]) and the last compose's ([`SAW_MODAL`]), read inline, so a
    /// step that changed nothing reads no box.
    flags: u8,
}

impl CommandBits {
    /// `bar`'s words: every gated item enabled, no item checked, no title
    /// set.
    pub(crate) const fn new(bar: &'static CheckedBar) -> Self {
        Self {
            bar,
            enabled: u64::MAX,
            checked: 0,
            app: None,
            input: 0,
            dirty: true,
            flags: 0,
        }
    }

    fn set_title(&mut self, id: CommandId, title: &str) {
        let entry = self.bar.index().title_entry(id);
        debug_assert!(
            entry.is_some(),
            "set_command_title: {id:?} is not a retitled item of the window's Config::menu_bar"
        );
        if let Some(entry) = entry {
            self.write_title(entry, MenuText::new(title));
        }
    }

    /// Entry `entry` of the run-time titles to `text`: no box made, and no
    /// mark, when it holds `text` already (a window with no box holds every
    /// entry empty).
    fn write_title(&mut self, entry: usize, text: MenuText) {
        let app = match &mut self.app {
            Some(app) => app,
            None if text.is_empty() => return,
            None => self.app.insert(Box::default()),
        };
        if app.titles.set(entry, text) {
            self.flags |= TITLES;
        }
    }

    /// The Edit menu's Undo and Redo, for the window's undo history (the
    /// app undo hub's): each enabled with its action's name (empty for a
    /// plain "Undo"), or greyed for `None`. The menu shows them as it opens;
    /// while it matches a typed chord they answer yes whatever these say.
    pub(crate) fn set_edit_titles(&mut self, undo: Option<MenuText>, redo: Option<MenuText>) {
        if self.app.is_none() && undo.is_none() && redo.is_none() {
            return;
        }
        let app = self.app.get_or_insert_default();
        if app.titles.set_edit(undo, redo) {
            self.flags |= TITLES;
        }
    }

    /// The focus moved: the Edit menu is composed again at the iteration's
    /// end, as a field's report counts only while its node has the focus.
    /// One store at a focus move, and none for a window with no app box
    /// (no history and no report to compose).
    pub(crate) const fn focus_moved(&mut self) {
        if self.app.is_some() {
            self.flags |= UNDO;
        }
    }

    fn set_enabled(&mut self, id: CommandId, enabled: bool) {
        let bit = self.bar.index().gated_bit(id);
        debug_assert!(
            bit.is_some(),
            "set_command_enabled: {id:?} is not a gated item of the window's Config::menu_bar"
        );
        if let Some(bit) = bit {
            self.dirty |= set_bit(&mut self.enabled, bit, enabled);
        }
    }

    fn set_checked(&mut self, id: CommandId, checked: bool) {
        let bit = self.bar.index().checkable_bit(id);
        debug_assert!(
            bit.is_some(),
            "set_command_checked: {id:?} is not a checkable item of the window's Config::menu_bar"
        );
        if let Some(bit) = bit {
            self.dirty |= set_bit(&mut self.checked, bit, checked);
        }
    }
}

/// Set or clear `bit` of `word`; whether that changed it.
const fn set_bit(word: &mut u64, bit: u32, on: bool) -> bool {
    let old = *word;
    let mask = 1 << bit;
    *word = if on { old | mask } else { old & !mask };
    *word != old
}

/// The app's menu items, from a handler or a setup.
impl Lease<'_> {
    /// Enable or disable the app's item `id` in this window's menu bar: an
    /// item the bar declares [`gated`](kui_types::Item::gated), which
    /// starts enabled. The menu greys a disabled item, and its typed chord
    /// goes on to the window as a key-down. A `Props` body writes it with
    /// [`PropsCx::set_command_enabled`], an ingest's apply with
    /// [`Marks::set_command_enabled`]. The window hands its words to the
    /// host at the end of the step that wrote them, covered or hidden too
    /// (one compare, then two atomic stores); a write that changes nothing
    /// hands over nothing.
    ///
    /// Until then the menu matches presses against the old words, and
    /// commands already waiting in the window are still delivered: a press
    /// the menu took before the hand-over reaches its handler after this
    /// call, so a handler that must not run while its item is disabled
    /// checks its own state.
    ///
    /// The bits are per window, and the menu shows the key window's.
    ///
    /// # Panics
    ///
    /// In a debug build, when `id` is not a gated item of the window's bar
    /// ([`Config::menu_bar`](super::Config::menu_bar)); a release build
    /// ignores the call.
    pub fn set_command_enabled(&mut self, id: CommandId, enabled: bool) {
        self.phases.marks.commands.set_enabled(id, enabled);
    }

    /// Show or clear the check mark beside the app's item `id` in this
    /// window's menu bar: an item the bar declares
    /// [`checkable`](kui_types::Item::checkable), which starts with none.
    /// Handed to the host as [`Self::set_command_enabled`]'s bits are.
    ///
    /// # Panics
    ///
    /// In a debug build, when `id` is not a checkable item of the window's
    /// bar; a release build ignores the call.
    pub fn set_command_checked(&mut self, id: CommandId, checked: bool) {
        self.phases.marks.commands.set_checked(id, checked);
    }

    /// Set the title of the app's item `id` in this window's menu bar: an
    /// item the bar declares [`retitled`](kui_types::Item::retitled), which
    /// shows its declared title until this is called. An empty `title`
    /// shows the declared one again; one longer than 63 bytes is cut on a
    /// character boundary and ends with "…" ([`MenuText::new`]). A hint
    /// the bar declares still follows it ("Title (B)"). A `Props` body
    /// writes it with [`PropsCx::set_command_title`], an ingest's apply
    /// with [`Marks::set_command_title`].
    ///
    /// The window hands a changed title to the host at the end of the step
    /// that wrote it, covered or hidden too, and wakes nothing: the menu
    /// takes it as it next opens, never while it matches a typed chord. A
    /// title equal to the one set marks nothing. The window's first title
    /// write allocates its app box (its titles and its undo hub), once,
    /// unless an undo push or a field's report made it first.
    ///
    /// The titles are per window, and the menu shows the key window's.
    ///
    /// # Panics
    ///
    /// In a debug build, when `id` is not a retitled item of the window's
    /// bar; a release build ignores the call.
    pub fn set_command_title(&mut self, id: CommandId, title: &str) {
        self.phases.marks.commands.set_title(id, title);
    }
}

/// The app's menu items, from a `Props` body: a bridge that reads what an
/// item should show writes it here as it runs.
impl PropsCx<'_> {
    /// [`Lease::set_command_enabled`], from a `Props` body.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_enabled`].
    pub fn set_command_enabled(&mut self, id: CommandId, enabled: bool) {
        self.commands.set_enabled(id, enabled);
    }

    /// [`Lease::set_command_checked`], from a `Props` body.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_checked`].
    pub fn set_command_checked(&mut self, id: CommandId, checked: bool) {
        self.commands.set_checked(id, checked);
    }

    /// [`Lease::set_command_title`], from a `Props` body.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_title`].
    pub fn set_command_title(&mut self, id: CommandId, title: &str) {
        self.commands.set_title(id, title);
    }
}

/// The app's menu items, from an ingest's apply: a feed's event can
/// enable an item with no frame, in a window that is covered or hidden.
impl Marks {
    /// [`Lease::set_command_enabled`], from an ingest's apply.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_enabled`].
    pub fn set_command_enabled(&mut self, id: CommandId, enabled: bool) {
        self.commands.set_enabled(id, enabled);
    }

    /// [`Lease::set_command_checked`], from an ingest's apply.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_checked`].
    pub fn set_command_checked(&mut self, id: CommandId, checked: bool) {
        self.commands.set_checked(id, checked);
    }

    /// [`Lease::set_command_title`], from an ingest's apply.
    ///
    /// # Panics
    ///
    /// As [`Lease::set_command_title`].
    pub fn set_command_title(&mut self, id: CommandId, title: &str) {
        self.commands.set_title(id, title);
    }
}

impl Phases {
    /// The window's menu words, enabled then checked, when a write changed
    /// them since the last take ([`Lease::set_command_enabled`]); `None`
    /// otherwise, at the cost of one compare. The window's first take
    /// carries them, written or not. The window hands them to its host at
    /// the end of each step.
    pub const fn take_command_words(&mut self) -> Option<(u64, u64)> {
        let bits = &mut self.marks.commands;
        if bits.dirty {
            bits.dirty = false;
            Some((bits.enabled, bits.checked))
        } else {
            None
        }
    }

    /// The window's menu words as they stand, enabled then checked, read
    /// without taking them: the next [`Self::take_command_words`] answers
    /// as it would have. A window gives them to a host's cell as it is
    /// attached, so the host's menu shows the setup's words before the
    /// window's first step.
    pub const fn command_words(&self) -> (u64, u64) {
        let bits = &self.marks.commands;
        (bits.enabled, bits.checked)
    }

    /// The window's run-time menu titles that changed since the last take
    /// ([`Lease::set_command_title`]), taken: the Edit pair's enabled bits
    /// (bit 0 Undo, bit 1 Redo), and each changed entry
    /// ([`CommandIndex::TITLES`](kui_types::CommandIndex::TITLES)) with its
    /// text and stamp, in entry order. `None` when nothing changed, at the
    /// cost of one compare of an inline byte: the titles' box is not read.
    /// The window hands them to its host at the end of each step, with no
    /// wake.
    pub fn take_menu_titles(
        &mut self,
    ) -> Option<(u8, impl Iterator<Item = (usize, MenuText, u32)> + '_)> {
        let bits = &mut self.marks.commands;
        if bits.flags & TITLES == 0 {
            return None;
        }
        bits.flags &= !TITLES;
        let titles = &mut bits.app.as_mut()?.titles;
        let (edit, mask) = titles.take();
        let titles = &*titles;
        Some((edit, titles.entries(mask)))
    }
}
