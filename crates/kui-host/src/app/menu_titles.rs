//! Run-time menu titles: Undo's and Redo's action names and enabled bits,
//! and the bar's retitled items' titles (`kui_types::Item::retitled`).
//!
//! **The window's side** ([`MenuTitles`], in its host-call cell): at the
//! end of a step that changed titles, the UI thread locks the slot, copies
//! only the changed entries with their stamps and the slot's generation,
//! unlocks, stores the Edit pair's two enabled bits (relaxed), then bumps
//! the generation (`Release`). It wakes nothing: no frame and no
//! main-thread turn follow a title change.
//!
//! **The menu's side** (macOS; the bar's records, kept on the main thread
//! while the bar lives): the key window's text view retitles inside the
//! `validateMenuItem:` it already answers, and only as the menu opens.
//! - While the view offers a typed chord to the menu (its own search, and
//!   the item it fires itself, `menu_fire`), validation reads the enabled
//!   bits alone: one atomic load, no lock, no title call. No one sees a
//!   title during a chord.
//! - Otherwise it loads the generation (`Acquire`). When it differs from
//!   the one the bar last saw for this window, it locks the slot and copies
//!   the entries whose stamp differs from the bar's record for this
//!   window. Then, for the item validated, it composes the title when the
//!   record moved, and calls `setTitle:` when that title differs from the
//!   item's, or when the item's title is not the one KUI composed last
//!   (`isEqualToString:`: a key panel or AppKit's own validation retitled
//!   the shared item).
//!
//! The records keep the (window, stamp) each item shows, so a second
//! window's titles (W9) show when it becomes key, with no change of
//! format. Undo's and Redo's prefix is AppKit's localized one, from one
//! `NSUndoManager` the bar keeps (`undoMenuTitleForUndoActionName:`); off
//! macOS it is English, "Undo Move" ([`english_edit_title`]).
//!
//! **Cost.** A step that changed no title: none here (the window reads one
//! inline byte). A change: one lock held for the changed entries' copies
//! (64-byte inline texts), one relaxed store, one release store, no
//! allocation. A menu open with nothing changed: one acquire load, and per
//! retitled item validated a scan of at most 18 records and one
//! `isEqualToString:`. A changed item: one lock per window change, one
//! composed `NSString` and one `setTitle:`.

use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering};

use kui_types::{CommandIndex, MenuText};
use parking_lot::Mutex;

/// A window's run-time menu titles as its UI thread publishes them, in its
/// host-call cell (`HostCallCell::titles`). See the module docs.
pub struct MenuTitles {
    /// The window's key in the bar's records, process-wide.
    id: u64,
    /// Bumped (`Release`) after each publish that copied entries; the menu
    /// loads it (`Acquire`) as it opens.
    generation: AtomicU32,
    /// The Edit pair's enabled bits: bit 0 Undo, bit 1 Redo.
    edit: AtomicU8,
    /// The entries, each with its stamp, and the generation they hold.
    slot: Mutex<TitleSlot>,
}

/// The entries a window published, and the generation of the last publish
/// that wrote them.
struct TitleSlot {
    generation: u32,
    entries: [(MenuText, u32); CommandIndex::TITLES],
}

/// Undo's enabled bit.
const UNDO_ON: u8 = 1;
/// Redo's.
const REDO_ON: u8 = 1 << 1;

impl MenuTitles {
    /// A window's titles before it publishes any: every entry empty and
    /// unstamped (the declared titles), Undo and Redo greyed.
    pub fn new() -> Self {
        /// Window keys, from 1, process-wide: 0 is the records' "none".
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            generation: AtomicU32::new(0),
            edit: AtomicU8::new(0),
            slot: Mutex::new(TitleSlot {
                generation: 0,
                entries: [(MenuText::EMPTY, 0); CommandIndex::TITLES],
            }),
        }
    }

    /// UI thread: publish the Edit pair's enabled bits (bit 0 Undo, bit 1
    /// Redo) and the `changed` entries, each with its text and stamp
    /// (kui-core's `Phases::take_menu_titles`). One lock held for the
    /// copies, one relaxed store, one release store; with no entry
    /// changed, the store of the bits alone. No wake, no allocation.
    pub fn publish(&self, edit: u8, changed: impl IntoIterator<Item = (usize, MenuText, u32)>) {
        self.publish_then(edit, changed, || {});
    }

    /// [`Self::publish`], running `between` after the slot's write and
    /// before the generation's bump (`testing`): a test's reader runs
    /// there, as a main thread that opens the menu mid-publish does.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub fn publish_between(
        &self,
        edit: u8,
        changed: impl IntoIterator<Item = (usize, MenuText, u32)>,
        between: impl FnOnce(),
    ) {
        self.publish_then(edit, changed, between);
    }

    fn publish_then(
        &self,
        edit: u8,
        changed: impl IntoIterator<Item = (usize, MenuText, u32)>,
        between: impl FnOnce(),
    ) {
        // The UI thread is the only writer: its own last store.
        let next = self.generation.load(Ordering::Relaxed).wrapping_add(1);
        let mut changed = changed.into_iter().peekable();
        let wrote = changed.peek().is_some();
        if wrote {
            let mut slot = self.slot.lock();
            for (entry, text, stamp) in changed {
                slot.entries[entry] = (text, stamp);
            }
            slot.generation = next;
        }
        // Relaxed: each bit is the whole of what it says, and nothing is
        // published through it.
        self.edit.store(edit, Ordering::Relaxed);
        between();
        if wrote {
            // Release: a menu that loads this generation (`Acquire`) and
            // then locks finds the entries it bumped for.
            self.generation.store(next, Ordering::Release);
        }
    }

    /// Whether the window's undo history holds something to undo (`undo`)
    /// or to redo: one relaxed load.
    pub fn history(&self, undo: bool) -> bool {
        let bit = if undo { UNDO_ON } else { REDO_ON };
        self.edit.load(Ordering::Relaxed) & bit != 0
    }

    /// The window's key in the bar's records.
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// The generation of the last publish that copied entries
    /// (`testing`): one per lock the publishes took.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    /// Entry `entry` as published, its text and its stamp (`testing`).
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub fn entry(&self, entry: usize) -> (MenuText, u32) {
        self.slot.lock().entries[entry]
    }
}

impl Default for MenuTitles {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MenuTitles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MenuTitles")
            .field("id", &self.id)
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .field("edit", &self.edit.load(Ordering::Relaxed))
            .finish_non_exhaustive()
    }
}

/// Undo's or Redo's title for the action `name`, as the menu shows it off
/// macOS.
///
/// "Undo Move", or "Undo" alone for an empty name. English until KUI has
/// string catalogs; macOS uses AppKit's localized prefix instead.
pub fn english_edit_title(undo: bool, name: &str) -> String {
    let verb = if undo { "Undo" } else { "Redo" };
    if name.is_empty() {
        verb.to_owned()
    } else {
        format!("{verb} {name}")
    }
}

/// The counts of the menu side's work on this thread: the headless menu
/// tests' bars (`menu/chord_no_retitle`, `menu/open_unchanged`,
/// `menu/open_changed`). Counted only with `testing` ([`counts`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TitleCounts {
    /// Generation loads (one per retitled item validated at a menu open).
    pub loads: u32,
    /// Locks of a window's slot.
    pub locks: u32,
    /// Titles composed.
    pub composed: u32,
    /// `setTitle:` calls.
    pub set_titles: u32,
}

impl std::ops::Sub for TitleCounts {
    type Output = Self;

    fn sub(self, earlier: Self) -> Self {
        Self {
            loads: self.loads - earlier.loads,
            locks: self.locks - earlier.locks,
            composed: self.composed - earlier.composed,
            set_titles: self.set_titles - earlier.set_titles,
        }
    }
}

#[cfg(feature = "testing")]
thread_local! {
    static COUNTS: std::cell::Cell<TitleCounts> = const {
        std::cell::Cell::new(TitleCounts { loads: 0, locks: 0, composed: 0, set_titles: 0 })
    };
}

/// The menu side's counts on this thread so far (`testing`).
#[cfg(feature = "testing")]
pub fn counts() -> TitleCounts {
    COUNTS.get()
}

/// Count one of the menu side's steps (`testing`; nothing otherwise).
#[cfg(feature = "testing")]
fn count(step: impl FnOnce(&mut TitleCounts)) {
    COUNTS.with(|counts| {
        let mut now = counts.get();
        step(&mut now);
        counts.set(now);
    });
}

/// Count one of the menu side's steps: nothing without `testing`.
#[cfg(not(feature = "testing"))]
#[inline(always)]
fn count(_step: impl FnOnce(&mut TitleCounts)) {}

#[cfg(target_os = "macos")]
pub(crate) use mac::{Records, install, retitle, uninstall};

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::sync::atomic::Ordering;

    use kui_types::{CommandIndex, Item, MenuText};
    use objc2_06::MainThreadMarker;
    use objc2_06::rc::Retained;
    use objc2_app_kit_03::{NSMenu, NSMenuItem};
    use objc2_foundation_03::{NSString, NSUndoManager};

    use super::{MenuTitles, count};

    /// What an item shows when the window set no title: Undo's or Redo's
    /// prefix alone, or a retitled item's declared title and hint.
    #[derive(Clone, Copy, Debug)]
    enum Declared {
        /// Undo (`true`) or Redo.
        Edit(bool),
        /// A retitled item of the bar.
        App {
            title: &'static str,
            hint: Option<&'static str>,
        },
    }

    /// One retitled item of the bar, on the main thread.
    struct Record {
        item: Retained<NSMenuItem>,
        declared: Declared,
        /// The newest entry copied for it: its (window, stamp), (0, 0) for
        /// the declared title, and its text.
        wanted: (u64, u32),
        text: MenuText,
        /// The (window, stamp) whose title KUI set on the item, and that
        /// title.
        shown: (u64, u32),
        composed: Retained<NSString>,
    }

    /// The bar's retitled items, by entry, and the window whose generation
    /// it last saw.
    pub(crate) struct Records {
        mtm: MainThreadMarker,
        records: [Option<Record>; CommandIndex::TITLES],
        /// (window, generation) last copied from.
        seen: (u64, u32),
        /// The prefix's formatter, made at the first Edit title composed.
        formatter: Option<Retained<NSUndoManager>>,
    }

    impl Records {
        /// No records, for the bar `Built` makes.
        pub(crate) fn new(mtm: MainThreadMarker) -> Self {
            Self {
                mtm,
                records: [const { None }; CommandIndex::TITLES],
                seen: (0, 0),
                formatter: None,
            }
        }

        /// The Edit menu's Undo and Redo items.
        pub(crate) fn edit(&mut self, undo: Retained<NSMenuItem>, redo: Retained<NSMenuItem>) {
            self.add(CommandIndex::UNDO_TITLE, undo, Declared::Edit(true));
            self.add(CommandIndex::REDO_TITLE, redo, Declared::Edit(false));
        }

        /// A retitled item of the bar, at its `entry`
        /// (`CommandIndex::title_entry`), declared as `declared`.
        pub(crate) fn app(&mut self, entry: usize, item: Retained<NSMenuItem>, declared: &Item) {
            let declared = Declared::App {
                title: declared.title(),
                hint: declared.hint_text(),
            };
            self.add(entry, item, declared);
        }

        fn add(&mut self, entry: usize, item: Retained<NSMenuItem>, declared: Declared) {
            let composed = item.title();
            self.records[entry] = Some(Record {
                item,
                declared,
                wanted: (0, 0),
                text: MenuText::EMPTY,
                shown: (0, 0),
                composed,
            });
        }

        /// Copy `titles`' entries whose stamp differs from the records'
        /// for its window, when its generation moved since the last copy:
        /// one acquire load, and the lock only then.
        fn refresh(&mut self, titles: &MenuTitles) {
            count(|c| c.loads += 1);
            let generation = titles.generation.load(Ordering::Acquire);
            let id = titles.id;
            if self.seen == (id, generation) {
                return;
            }
            count(|c| c.locks += 1);
            let slot = titles.slot.lock();
            // A generation is bumped after its slot's write: the slot is at
            // least as new as the generation that sent the menu here.
            debug_assert!(
                slot.generation.wrapping_sub(generation) < 1 << 31,
                "the slot ({}) is older than its generation ({generation})",
                slot.generation
            );
            for (record, &(text, stamp)) in self.records.iter_mut().zip(&slot.entries) {
                let Some(record) = record else { continue };
                let wanted = if stamp == 0 { (0, 0) } else { (id, stamp) };
                if record.wanted != wanted {
                    record.wanted = wanted;
                    record.text = text;
                }
            }
            drop(slot);
            self.seen = (id, generation);
        }

        /// The title to set on `item`, if it is one of the bar's retitled
        /// items and its title is not the one it should show; the record
        /// takes it as set.
        fn title_for(
            &mut self,
            titles: &MenuTitles,
            item: &NSMenuItem,
        ) -> Option<Retained<NSString>> {
            let entry = self.records.iter().position(|record| {
                record
                    .as_ref()
                    .is_some_and(|record| std::ptr::eq(Retained::as_ptr(&record.item), item))
            })?;
            self.refresh(titles);
            let record = self.records[entry].as_mut()?;
            let current = item.title();
            if record.wanted != record.shown {
                count(|c| c.composed += 1);
                let composed = compose(
                    record.declared,
                    record.text.as_str(),
                    &mut self.formatter,
                    self.mtm,
                );
                record.shown = record.wanted;
                record.composed = composed;
                if !current.isEqualToString(&record.composed) {
                    return Some(record.composed.clone());
                }
                return None;
            }
            (!current.isEqualToString(&record.composed)).then(|| record.composed.clone())
        }
    }

    /// The title `declared` shows with `text`: Undo's and Redo's from
    /// AppKit's formatter (the prefix alone, trimmed, for an empty name), a
    /// retitled item's text (its declared title when empty) and hint.
    fn compose(
        declared: Declared,
        text: &str,
        formatter: &mut Option<Retained<NSUndoManager>>,
        mtm: MainThreadMarker,
    ) -> Retained<NSString> {
        match declared {
            Declared::Edit(undo) => {
                let formatter = formatter.get_or_insert_with(|| NSUndoManager::new(mtm));
                let name = NSString::from_str(text);
                let title = if undo {
                    formatter.undoMenuTitleForUndoActionName(&name)
                } else {
                    formatter.redoMenuTitleForUndoActionName(&name)
                };
                if !text.is_empty() {
                    return title;
                }
                // The formatter keeps the space before an empty name
                // ("Undo "): the prefix alone is the trimmed title.
                NSString::from_str(title.to_string().trim())
            }
            Declared::App { title, hint } => {
                let title = if text.is_empty() { title } else { text };
                match hint {
                    Some(hint) => NSString::from_str(&format!("{title} ({hint})")),
                    None => NSString::from_str(title),
                }
            }
        }
    }

    thread_local! {
        /// The installed bar's records (main thread), keyed by the bar's
        /// main menu.
        static RECORDS: RefCell<Option<(usize, Records)>> = const { RefCell::new(None) };
    }

    /// Install the records of the bar whose main menu is `main`, replacing
    /// any: the main menu's bar is the one validated.
    pub(crate) fn install(main: &NSMenu, records: Records) {
        let key = std::ptr::from_ref(main).addr();
        RECORDS.set(Some((key, records)));
    }

    /// Drop the records of the bar whose main menu is `main`, as the bar
    /// drops; a newer bar's, installed before this one dropped, stay.
    pub(crate) fn uninstall(main: &NSMenu) {
        let key = std::ptr::from_ref(main).addr();
        let dropped = RECORDS.with(|records| {
            let mut records = records.borrow_mut();
            if records
                .as_ref()
                .is_some_and(|&(installed, _)| installed == key)
            {
                records.take()
            } else {
                None
            }
        });
        drop(dropped);
    }

    /// Main thread, as AppKit validates `item` outside a chord offer (the
    /// menu opening): retitle it from `titles`, the key window's, when it
    /// is one of the bar's retitled items whose title is not the one it
    /// should show (module docs), through `set`, which makes the
    /// `setTitle:` call (timed by the view as its `setState:` calls are).
    /// The records are not borrowed across the call, and a validation
    /// inside another (re-entered) does nothing.
    pub(crate) fn retitle(titles: &MenuTitles, item: &NSMenuItem, set: impl FnOnce(&NSString)) {
        let title = RECORDS.with(|records| {
            let mut records = records.try_borrow_mut().ok()?;
            records.as_mut()?.1.title_for(titles, item)
        });
        if let Some(title) = title {
            count(|c| c.set_titles += 1);
            set(&title);
        }
    }
}

#[cfg(test)]
mod tests {
    use kui_types::{CommandIndex, MenuText};

    use super::{MenuTitles, english_edit_title};

    /// Off macOS the prefix is English; an empty name is the verb alone.
    #[test]
    fn the_english_prefix() {
        assert_eq!(english_edit_title(true, "Move"), "Undo Move");
        assert_eq!(english_edit_title(false, "Move"), "Redo Move");
        assert_eq!(english_edit_title(true, ""), "Undo");
    }

    /// A publish stores the bits, and bumps the generation only when it
    /// copied entries; the slot holds each entry's newest text and stamp.
    #[test]
    fn a_publish_bumps_only_for_entries() {
        let titles = MenuTitles::new();
        assert!(
            !titles.history(true) && !titles.history(false),
            "greyed at first"
        );
        titles.publish(0b01, []);
        assert!(titles.history(true) && !titles.history(false));
        assert_eq!(
            titles.generation.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "the bits alone"
        );
        let undo = CommandIndex::UNDO_TITLE;
        titles.publish(0b11, [(undo, MenuText::new("Move"), 4)]);
        titles.publish(0b11, [(undo, MenuText::new("Paint"), 5)]);
        assert_eq!(
            titles.generation.load(std::sync::atomic::Ordering::Relaxed),
            2
        );
        let slot = titles.slot.lock();
        assert_eq!(slot.generation, 2);
        assert_eq!(
            slot.entries[undo],
            (MenuText::new("Paint"), 5),
            "the newest"
        );
        assert_eq!(
            slot.entries[undo + 1],
            (MenuText::EMPTY, 0),
            "the rest untouched"
        );
        drop(slot);
        assert_ne!(MenuTitles::new().id(), titles.id(), "a key per window");
    }
}
