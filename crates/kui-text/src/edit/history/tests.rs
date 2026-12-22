use kui_types::{EditDirection, EditUnit, Utf16Range};

use super::{HistoryLimits, Recording, TextHistory, Top, UndoKind};
use crate::edit::{Applied, Edit, EditBuffer, PlainLine, Selection};

use UndoKind::{Cut, Delete, Paste, Typing};

/// A buffer, its history, and the window's newest undo stamp, stamped as a
/// field stamps: after each recorded edit that opened a group.
struct Rig {
    buffer: EditBuffer,
    history: TextHistory,
    newest: u64,
}

impl Rig {
    fn new(text: &str) -> Self {
        Self::with(text, true, HistoryLimits::DEFAULT)
    }

    fn with(text: &str, single: bool, limits: HistoryLimits) -> Self {
        Self {
            buffer: EditBuffer::with_text(text, single),
            history: TextHistory::new(limits),
            newest: 0,
        }
    }

    fn edit(&mut self, edit: Edit<'_>, kind: UndoKind) -> Applied {
        let into = Recording {
            history: &mut self.history,
            kind,
            newest: self.newest,
        };
        let applied = self.buffer.apply_recorded(edit, &PlainLine, into);
        if self.history.wants_stamp() {
            self.newest += 1;
            self.history.set_stamp(self.newest);
        }
        applied
    }

    /// Type `text`, one character a key.
    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            let _ = self.edit(insert(c.encode_utf8(&mut [0; 4])), Typing);
        }
    }

    fn delete(&mut self, dir: EditDirection, times: usize) {
        for _ in 0..times {
            let unit = EditUnit::Grapheme;
            let _ = self.edit(Edit::Delete { dir, unit }, Delete);
        }
    }

    fn select(&mut self, anchor: usize, head: usize) {
        let _ = self.edit(Edit::SetSelection { anchor, head }, Typing);
    }

    fn mark(&mut self, text: &str, replace: Option<Utf16Range>) -> Applied {
        let units = text.encode_utf16().count() as u32;
        let step = Edit::SetMarked {
            text,
            selected: Utf16Range::empty(units),
            clauses: &[],
            replace,
        };
        self.edit(step, Typing)
    }

    fn undo(&mut self) -> Option<Applied> {
        self.history.undo(&mut self.buffer)
    }

    fn redo(&mut self) -> Option<Applied> {
        self.history.redo(&mut self.buffer)
    }

    fn text(&self) -> &str {
        self.buffer.text()
    }

    fn selection(&self) -> Selection {
        self.buffer.selection()
    }

    /// The groups an undo can reach.
    fn groups(&self) -> usize {
        self.history.entries.len() - self.history.redo
    }

    /// The records' bytes and offsets are whole: each group's bytes follow
    /// the last one's from the dead prefix on, an open composition's at the
    /// tail, and the newest group's inserted bytes are in the text.
    fn check(&self) {
        let history = &self.history;
        let mut end = history.dead;
        for entry in &history.entries {
            assert_eq!(entry.bytes as usize, end, "{history:?}");
            end = entry.end();
        }
        if let Some(pending) = history.composing {
            assert_eq!(pending.bytes, end, "{history:?}");
            end += pending.removed;
        }
        assert_eq!(history.arena.len(), end, "{history:?}");
        assert!(history.dead <= history.arena.len(), "{history:?}");
        if history.composing.is_none()
            && let Some(top) = history.top()
        {
            let at = top.at as usize;
            assert_eq!(
                self.text().as_bytes().get(at..at + top.inserted as usize),
                Some(&history.arena[top.inserted_bytes()]),
                "{history:?}"
            );
        }
    }
}

fn insert(text: &str) -> Edit<'_> {
    Edit::Insert {
        text,
        replace: None,
    }
}

const fn caret(at: usize) -> Selection {
    Selection::caret(at)
}

/// A typing run is one group of one record; its undo takes it all back
/// and puts the caret where the run began, its redo puts both back.
#[test]
fn a_typing_run_is_one_group_of_one_record() {
    let mut rig = Rig::new("say ");
    rig.typed("hello");
    assert_eq!(rig.text(), "say hello");
    assert_eq!(rig.history.entries.len(), 1, "{:?}", rig.history);
    assert_eq!(&rig.history.arena[..], b"hello");
    rig.check();
    let undone = rig.undo().expect("the run");
    assert_eq!((rig.text(), rig.selection()), ("say ", caret(4)));
    assert!(undone.text && undone.selection);
    assert_eq!(
        undone.change.map(|c| (c.at, c.removed, c.inserted)),
        Some((4, 5, 0))
    );
    assert!(rig.undo().is_none(), "nothing before it");
    let ends = rig.history.tops();
    assert_eq!(ends.undo, None);
    assert_eq!(
        ends.redo,
        Some(Top {
            stamp: Some(1),
            kind: Typing
        })
    );
    let _ = rig.redo().expect("the run again");
    assert_eq!((rig.text(), rig.selection()), ("say hello", caret(9)));
    assert!(rig.redo().is_none());
}

/// A Backspace run and a Forward Delete run are a group each; the
/// Backspace run's bytes come back in the text's order.
#[test]
fn backspace_and_forward_delete_runs_are_separate_groups() {
    let mut rig = Rig::new("abcdef");
    rig.select(4, 4);
    rig.delete(EditDirection::Backward, 3);
    assert_eq!(rig.text(), "aef");
    rig.delete(EditDirection::Forward, 2);
    assert_eq!(rig.text(), "a");
    assert_eq!(rig.groups(), 2, "{:?}", rig.history);
    rig.check();
    let _ = rig.undo().expect("the forward run");
    assert_eq!((rig.text(), rig.selection()), ("aef", caret(1)));
    let _ = rig.undo().expect("the backward run");
    assert_eq!((rig.text(), rig.selection()), ("abcdef", caret(4)));
}

/// A caret move, a selection change and a seal each end the open group,
/// even when the caret comes back to where the run left it: the typing
/// after it is a group of its own.
#[test]
fn a_caret_move_or_a_selection_change_ends_the_group() {
    let mut rig = Rig::new("");
    rig.typed("ab");
    for dir in [EditDirection::Left, EditDirection::Right] {
        let unit = EditUnit::Grapheme;
        let _ = rig.edit(
            Edit::Move {
                dir,
                unit,
                extend: false,
            },
            Typing,
        );
    }
    rig.typed("c");
    assert_eq!((rig.text(), rig.groups()), ("abc", 2));
    rig.select(0, 3);
    rig.select(3, 3);
    rig.typed("d");
    assert_eq!(rig.groups(), 3);
    rig.history.seal();
    rig.typed("e");
    assert_eq!((rig.text(), rig.groups()), ("abcde", 4));
    rig.typed("f");
    assert_eq!(rig.groups(), 4, "the run goes on after a group opens");
    rig.check();
}

/// A paste and a cut are groups of their own, between typing on either
/// side of them.
#[test]
fn a_paste_and_a_cut_are_groups_of_their_own() {
    let mut rig = Rig::new("");
    rig.typed("a");
    let _ = rig.edit(insert("xy"), Paste);
    let _ = rig.edit(insert("z"), Paste);
    rig.typed("b");
    assert_eq!((rig.text(), rig.groups()), ("axyzb", 4));
    rig.select(1, 3);
    let _ = rig.edit(
        Edit::Delete {
            dir: EditDirection::Backward,
            unit: EditUnit::Grapheme,
        },
        Cut,
    );
    assert_eq!((rig.text(), rig.groups()), ("azb", 5));
    assert_eq!(
        rig.history.tops().undo,
        Some(Top {
            stamp: Some(rig.newest),
            kind: Cut
        })
    );
    let _ = rig.undo();
    assert_eq!(
        (rig.text(), rig.selection()),
        ("axyzb", Selection { anchor: 1, head: 3 })
    );
}

/// An edit that changes no text opens no group and asks for no stamp: a
/// Backspace at the start, an empty insert, a paste of the selected text
/// over itself.
#[test]
fn an_edit_that_changes_nothing_opens_nothing() {
    let mut rig = Rig::new("ab");
    rig.select(0, 0);
    rig.delete(EditDirection::Backward, 1);
    let _ = rig.edit(insert(""), Typing);
    rig.select(0, 1);
    let _ = rig.edit(insert("a"), Paste);
    assert_eq!((rig.history.is_empty(), rig.newest), (true, 0));
    assert!(rig.history.arena.is_empty());
}

/// The open group takes an edit only while its stamp is the window's
/// newest: an undo step of the app's in between, or a group the widget
/// never stamped, opens a new one.
#[test]
fn a_group_is_extended_only_while_its_stamp_is_the_newest() {
    let mut rig = Rig::new("");
    rig.typed("ab");
    assert_eq!(rig.groups(), 1);
    rig.newest += 1;
    rig.typed("c");
    assert_eq!(rig.groups(), 2, "the app's step came in between");
    // A group opened (after a seal) and never stamped.
    rig.history.seal();
    let into = Recording {
        history: &mut rig.history,
        kind: Typing,
        newest: rig.newest,
    };
    let _ = rig.buffer.apply_recorded(insert("d"), &PlainLine, into);
    assert!(rig.history.wants_stamp());
    rig.typed("e");
    assert_eq!((rig.text(), rig.groups()), ("abcde", 4), "never stamped");
}

/// A composition is one change, kept at its end: kana to kanji to a
/// commit joins the typing at the caret; a later one after a sealed group
/// is a group of its own, and no step before its end asks for a stamp.
#[test]
fn a_composition_is_one_change() {
    let mut rig = Rig::new("");
    rig.typed("x");
    for step in [
        "k",
        "\u{304B}",
        "\u{304B}n",
        "\u{304B}\u{306A}",
        "\u{4EEE}\u{540D}",
    ] {
        let _ = rig.mark(step, None);
        assert_eq!(rig.history.entries.len(), 1, "{step}");
    }
    let _ = rig.edit(Edit::Unmark, Typing);
    assert_eq!((rig.text(), rig.groups()), ("x\u{4EEE}\u{540D}", 1));
    rig.check();

    rig.history.seal();
    let stamp = rig.newest;
    for step in ["s", "\u{3059}"] {
        let _ = rig.mark(step, None);
        assert!(!rig.history.wants_stamp(), "no stamp before the end");
        assert_eq!(rig.newest, stamp);
    }
    let _ = rig.edit(insert("\u{9162}"), Typing);
    assert_eq!(rig.groups(), 2, "a commit in place ends it");
    assert_eq!(rig.newest, stamp + 1);
    let _ = rig.undo();
    assert_eq!(
        (rig.text(), rig.selection()),
        ("x\u{4EEE}\u{540D}", caret(7))
    );
    let _ = rig.undo();
    assert_eq!((rig.text(), rig.selection()), ("", caret(0)));
}

/// A cancel puts the text back. At a caret it records nothing; after a
/// start over a selection it records the selection's deletion, one
/// Delete group, whose undo brings the selection back.
#[test]
fn a_cancel_records_only_what_it_deleted() {
    let mut rig = Rig::new("abc");
    for step in ["k", "\u{304B}", ""] {
        let _ = rig.mark(step, None);
    }
    assert_eq!((rig.text(), rig.history.is_empty()), ("abc", true));
    assert!(rig.history.arena.is_empty());

    rig.select(1, 2);
    for step in ["k", "\u{304B}", ""] {
        let _ = rig.mark(step, None);
    }
    assert_eq!((rig.text(), rig.groups()), ("ac", 1));
    assert_eq!(rig.history.tops().undo.map(|top| top.kind), Some(Delete));
    rig.check();
    let _ = rig.undo();
    assert_eq!(
        (rig.text(), rig.selection()),
        ("abc", Selection { anchor: 1, head: 2 })
    );
}

/// A composition that begins anew elsewhere keeps the first as committed:
/// two changes. So does a step that reaches outside the composition's
/// span, then the rest of the composition. A step that replaces part of
/// the marked text, leaving the rest as committed text, stays inside the
/// composition: one change.
#[test]
fn a_restart_or_a_step_outside_makes_two_changes() {
    let mut rig = Rig::new("ab");
    let _ = rig.mark("\u{304B}", None);
    let elsewhere = Some(Utf16Range::empty(0));
    let _ = rig.mark("\u{304D}", elsewhere);
    let _ = rig.edit(Edit::Unmark, Typing);
    assert_eq!((rig.text(), rig.groups()), ("\u{304D}ab\u{304B}", 2));
    rig.check();

    let mut rig = Rig::new("a");
    let _ = rig.mark("\u{304B}", None);
    let _ = rig.mark("\u{304C}", Some(Utf16Range::new(0, 2)));
    let _ = rig.edit(Edit::Unmark, Typing);
    assert_eq!((rig.text(), rig.groups()), ("\u{304C}", 2));
    let _ = rig.undo();
    assert_eq!(rig.text(), "a\u{304B}");
    let _ = rig.undo();
    assert_eq!(rig.text(), "a");

    let mut rig = Rig::new("");
    let _ = rig.mark("\u{304B}\u{306A}", None);
    let _ = rig.mark("\u{30AB}", Some(Utf16Range::new(0, 1)));
    assert_eq!(rig.text(), "\u{30AB}\u{306A}");
    let _ = rig.edit(Edit::Unmark, Typing);
    assert_eq!((rig.text(), rig.groups()), ("\u{30AB}\u{306A}", 1));
    let _ = rig.undo().expect("the composition");
    assert_eq!(rig.text(), "");
}

/// Undo and redo wait while a composition is open, and leave its text
/// and the history as they are; a composition cancelled at the caret
/// keeps what could be redone.
#[test]
fn undo_and_redo_wait_for_a_composition_to_end() {
    let mut rig = Rig::new("");
    rig.typed("ab");
    rig.history.seal();
    rig.typed("c");
    let _ = rig.undo().expect("c");
    let _ = rig.mark("k", None);
    assert!(rig.undo().is_none() && rig.redo().is_none());
    assert_eq!((rig.text(), rig.groups(), rig.history.redo), ("abk", 1, 1));
    rig.check();
    let _ = rig.mark("", None);
    assert_eq!(rig.text(), "ab");
    let _ = rig.redo().expect("c again");
    assert_eq!(rig.text(), "abc");
}

/// An edit that changes no text keeps what could be redone: a
/// composition cancelled at the caret, a reconversion committed as it
/// was, a Backspace at the start, a caret move, an empty insert.
#[test]
fn an_edit_that_changes_no_text_keeps_the_redo() {
    let mut rig = Rig::new("");
    rig.typed("ab");
    rig.history.seal();
    rig.typed("cd");
    let _ = rig.undo().expect("cd");
    assert_eq!(rig.text(), "ab");
    for step in ["k", "\u{304B}", ""] {
        let _ = rig.mark(step, None);
    }
    rig.select(0, 2);
    let _ = rig.mark("ab", Some(Utf16Range::new(0, 2)));
    let _ = rig.edit(Edit::Unmark, Typing);
    rig.select(0, 0);
    rig.delete(EditDirection::Backward, 1);
    let _ = rig.edit(insert(""), Typing);
    assert_eq!((rig.text(), rig.history.redo), ("ab", 1));
    rig.check();
    let _ = rig.redo().expect("cd again");
    assert_eq!(rig.text(), "abcd");
}

/// A composition the history did not see begin, as after a clear in the
/// middle of it, records nothing: its marked text was never the user's,
/// and no undo puts it back.
#[test]
fn a_composition_after_a_clear_records_nothing() {
    let mut rig = Rig::new("");
    rig.typed("x");
    let _ = rig.mark("k", None);
    rig.history.clear();
    let _ = rig.mark("\u{304B}", None);
    let _ = rig.edit(Edit::Unmark, Typing);
    assert_eq!(rig.text(), "x\u{304B}");
    assert!(rig.history.is_empty(), "{:?}", rig.history);
    rig.typed("y");
    let _ = rig.undo().expect("the typing after it");
    assert_eq!(rig.text(), "x\u{304B}");
    assert!(rig.undo().is_none());
}

/// A deleted selection opens a run either way: a Backspace after it
/// joins it in front, a Forward Delete at its end. Typing over a
/// selection goes on as one run, whose undo brings the selection back;
/// an Option-Backspace joins a Backspace run.
#[test]
fn a_deleted_selection_a_typed_one_and_a_word_delete_join_their_runs() {
    let mut rig = Rig::new("abcdef");
    rig.select(2, 4);
    rig.delete(EditDirection::Backward, 2);
    assert_eq!((rig.text(), rig.groups()), ("aef", 1));
    // The selection's bytes, then the Backspace's, reversed, until the undo.
    assert_eq!(&rig.history.arena[..], b"cdb");
    let _ = rig.undo().expect("the run");
    assert_eq!(&rig.history.arena[..], b"bcd");
    assert_eq!(
        (rig.text(), rig.selection()),
        ("abcdef", Selection { anchor: 2, head: 4 })
    );

    let mut rig = Rig::new("abcdef");
    rig.select(2, 4);
    rig.delete(EditDirection::Forward, 2);
    assert_eq!((rig.text(), rig.groups()), ("abf", 1));
    assert_eq!(&rig.history.arena[..], b"cde");
    rig.check();

    let mut rig = Rig::new("one two");
    rig.select(4, 7);
    rig.typed("2nd");
    assert_eq!((rig.text(), rig.groups()), ("one 2nd", 1));
    let _ = rig.undo().expect("the run");
    assert_eq!(
        (rig.text(), rig.selection()),
        ("one two", Selection { anchor: 4, head: 7 })
    );

    let mut rig = Rig::new("one two");
    rig.delete(EditDirection::Backward, 1);
    let unit = EditUnit::Word;
    let dir = EditDirection::Backward;
    let _ = rig.edit(Edit::Delete { dir, unit }, Delete);
    assert_eq!((rig.text(), rig.groups()), ("one ", 1));
    assert_eq!(&rig.history.arena[..], b"owt");
    let _ = rig.undo().expect("the run");
    assert_eq!((rig.text(), rig.selection()), ("one two", caret(7)));
    assert_eq!(&rig.history.arena[..], b"two");
}

/// A deleted selection and the Backspaces and word deletes after it are
/// one group at any length, over characters of any size: one undo puts
/// the exact text and selection back, and a redo and an undo again keep
/// it.
#[test]
fn a_mixed_backspace_run_undoes_in_one_step() {
    let mut rig = Rig::new("ab é\u{1F44D}\u{1F3FD} wörd 日本xyz");
    let full = rig.text().to_owned();
    let start = full.find("xyz").expect("the selection");
    rig.select(start, full.len());
    rig.delete(EditDirection::Backward, 3);
    let unit = EditUnit::Word;
    let dir = EditDirection::Backward;
    let _ = rig.edit(Edit::Delete { dir, unit }, Delete);
    rig.delete(EditDirection::Backward, 3);
    let after = rig.text().to_owned();
    assert!(after.len() + 12 < full.len(), "{after:?}");
    assert_eq!(rig.groups(), 1, "{:?}", rig.history);
    rig.check();
    let selected = Selection {
        anchor: start,
        head: full.len(),
    };
    let _ = rig.undo().expect("the run");
    assert_eq!((rig.text(), rig.selection()), (full.as_str(), selected));
    let _ = rig.redo().expect("the run again");
    assert_eq!(rig.text(), after);
    let _ = rig.undo().expect("the run, again");
    assert_eq!((rig.text(), rig.selection()), (full.as_str(), selected));
    rig.check();

    let full = "x".repeat(1 << 20);
    let mut rig = Rig::new(&full);
    rig.select(1, full.len() - 1);
    rig.delete(EditDirection::Backward, 2);
    assert_eq!((rig.text(), rig.groups()), ("x", 1));
    let _ = rig.undo().expect("the run");
    assert_eq!(rig.text(), full);
}

/// A Backspace after a 1 MiB deleted selection joins its group for what
/// one after a 1-byte deleted selection does: it moves its own bytes, not
/// the group's. The least of 5 rounds.
#[cfg(target_os = "macos")]
#[test]
fn a_backspace_costs_the_same_after_any_deleted_selection() {
    use kui_counters::cpu::CpuReading;

    let backspace = |selected: usize| {
        (0..5)
            .map(|_| {
                let mut rig = Rig::new(&"x".repeat(selected + 2));
                rig.select(1, selected + 1);
                rig.delete(EditDirection::Backward, 1);
                // The arena's tail is written once before: the system hands
                // out a fresh page at the first write to it, and that would
                // be counted, now and then, after the large selection only.
                let len = rig.history.arena.len();
                rig.history.arena.resize(len + 64, 1);
                rig.history.arena.truncate(len);
                let before = CpuReading::start();
                rig.delete(EditDirection::Backward, 1);
                let spent = CpuReading::end().since(before).thread_instructions;
                assert_eq!((rig.text(), rig.groups()), ("x", 1));
                spent
            })
            .min()
            .expect("a round")
    };
    let byte = backspace(1);
    let large = backspace(1 << 20);
    assert!(
        large < byte + byte / 4 + 1_000,
        "a Backspace after a 1 MiB deleted selection retired {large} instructions; after 1 byte, {byte}"
    );
}

/// A reconversion of committed text is one change: the text it began
/// over, for the text it ends with.
#[test]
fn a_reconversion_is_one_change() {
    let mut rig = Rig::new("\u{4EEE}\u{540D}");
    rig.select(0, 6);
    let all = Some(Utf16Range::new(0, 2));
    let _ = rig.mark("\u{304B}\u{306A}", all);
    let _ = rig.mark("\u{30AB}\u{30CA}", None);
    let _ = rig.edit(Edit::Unmark, Typing);
    assert_eq!((rig.text(), rig.groups()), ("\u{30AB}\u{30CA}", 1));
    let _ = rig.undo();
    assert_eq!(
        (rig.text(), rig.selection()),
        ("\u{4EEE}\u{540D}", Selection { anchor: 0, head: 6 })
    );
}

/// An edit other than an insert or a step commits the composition as it
/// stands, then acts: a Backspace in a composition is two groups.
#[test]
fn an_edit_that_unmarks_first_commits_then_acts() {
    let mut rig = Rig::new("");
    let _ = rig.mark("\u{304B}\u{306A}", None);
    rig.delete(EditDirection::Backward, 1);
    assert_eq!((rig.text(), rig.groups()), ("\u{304B}", 2));
    let _ = rig.undo();
    assert_eq!(rig.text(), "\u{304B}\u{306A}");
    assert_eq!(
        rig.history.tops().undo,
        Some(Top {
            stamp: Some(rig.newest),
            kind: Typing
        }),
        "both groups of the one edit took its stamp"
    );
    let _ = rig.undo();
    assert_eq!(rig.text(), "");
}

/// Undo puts back the selection before the group, redo the selection
/// after it.
#[test]
fn undo_restores_before_and_redo_after() {
    let mut rig = Rig::new("one two");
    rig.select(4, 7);
    rig.typed("2");
    assert_eq!(rig.selection(), caret(5));
    let _ = rig.undo();
    assert_eq!(
        (rig.text(), rig.selection()),
        ("one two", Selection { anchor: 4, head: 7 })
    );
    let _ = rig.redo();
    assert_eq!((rig.text(), rig.selection()), ("one 2", caret(5)));
}

/// A new change drops what could be redone, and its bytes move down to
/// where the redone groups' began.
#[test]
fn a_new_change_drops_the_redo() {
    let mut rig = Rig::new("");
    rig.typed("ab");
    rig.history.seal();
    let _ = rig.edit(insert("long paste"), Paste);
    let _ = rig.undo();
    let _ = rig.undo();
    rig.typed("z");
    rig.check();
    assert!(rig.redo().is_none());
    assert_eq!(&rig.history.arena[..], b"z");
    let _ = rig.undo();
    assert_eq!(rig.text(), "");
}

/// A widget whose redo no longer holds drops it: the undone groups and
/// their bytes go, the rest stays, and the next edit opens a group as
/// ever. Nothing during a composition.
#[test]
fn forget_redo_drops_the_undone_groups_only() {
    let mut rig = Rig::new("");
    rig.typed("ab");
    rig.history.seal();
    let _ = rig.edit(insert(" pasted"), Paste);
    rig.history.seal();
    rig.typed("!");
    let _ = rig.undo().expect("!");
    let _ = rig.undo().expect("pasted");
    assert_eq!(rig.text(), "ab");
    rig.history.forget_redo();
    rig.check();
    assert!(rig.history.tops().redo.is_none());
    assert!(rig.redo().is_none());
    assert_eq!(&rig.history.arena[..], b"ab");
    rig.history.forget_redo();
    assert_eq!(&rig.history.arena[..], b"ab", "nothing to drop");
    rig.typed("c");
    let _ = rig.undo().expect("c");
    let _ = rig.undo().expect("ab");
    assert_eq!(rig.text(), "");
    let _ = rig.redo().expect("ab");
    let _ = rig.mark("k", None);
    rig.history.forget_redo();
    assert!(
        rig.history.tops().redo.is_some(),
        "kept during a composition"
    );
}

/// The history records the text as spliced: a single line's breaks as
/// the spaces they became, so a redo never puts a break back.
#[test]
fn the_history_records_the_folded_text() {
    let mut rig = Rig::new("");
    let _ = rig.edit(insert("a\r\nb\nc"), Paste);
    assert_eq!(rig.text(), "a b c");
    assert_eq!(&rig.history.arena[..], b"a b c");
    let _ = rig.undo().expect("the paste");
    assert_eq!(rig.text(), "");
    let _ = rig.redo().expect("the paste again");
    assert_eq!(rig.text(), "a b c");
}

/// A text the program changed behind the history is never spliced: the
/// undo finds other bytes where its group's were, clears the history and
/// does nothing.
#[test]
fn a_stale_history_clears_itself() {
    let mut rig = Rig::new("");
    rig.typed("abc");
    let _ = rig.buffer.apply(Edit::SetText("xyz"), &PlainLine);
    assert!(rig.undo().is_none());
    assert_eq!(rig.text(), "xyz");
    assert!(rig.history.is_empty());
    rig.typed("z");
    let _ = rig.buffer.apply(Edit::SetText(""), &PlainLine);
    assert!(rig.undo().is_none(), "the inserted bytes are gone");
}

/// Past 256 groups the oldest go; the newest 256 still undo, the last of
/// them to the text after the first groups.
#[test]
fn the_oldest_groups_go_past_the_group_limit() {
    let mut rig = Rig::new("");
    for k in 0..300 {
        let _ = rig.edit(insert(&format!("{}", k % 10)), Paste);
        rig.check();
    }
    assert_eq!(rig.history.entries.len(), 256);
    for _ in 0..256 {
        let _ = rig.undo().expect("a kept group");
    }
    assert!(rig.undo().is_none());
    assert_eq!(rig.text(), "01234567890123456789012345678901234567890123");
}

/// Past 1 MiB the oldest groups go too, the newest kept whatever its
/// size; the dead prefix moves out, and the kept groups still undo to the
/// right bytes.
#[test]
fn the_oldest_groups_go_past_the_byte_limit() {
    let mut rig = Rig::new("");
    let pieces: Vec<String> = (0..40_u8)
        .map(|k| char::from(b'a' + k % 26).to_string().repeat(64 << 10))
        .collect();
    for piece in &pieces {
        let _ = rig.edit(insert(piece), Paste);
        rig.check();
        let live = rig.history.arena.len() - rig.history.dead;
        assert!(live <= (1 << 20), "{live} bytes kept");
        assert!(
            rig.history.arena.len() <= 2 << 20,
            "the arena stays within twice the byte limit: {} bytes",
            rig.history.arena.len()
        );
    }
    let kept = rig.history.entries.len();
    assert_eq!(kept, 16);
    // Chunk 31 reaches half dead (16 dead, 16 live) and compacts, leaving
    // the 8 chunks after it as a dead prefix (16 live + 8 dead = 24).
    assert_eq!(
        rig.history.arena.len(),
        24 << 16,
        "the dead prefix moved out: {} bytes",
        rig.history.arena.len()
    );
    let at = |text: &str| text.len() / (64 << 10);
    for _ in 0..kept {
        let _ = rig.undo().expect("a kept group");
        rig.check();
    }
    assert_eq!(at(rig.text()), 40 - kept);
    assert_eq!(rig.text(), pieces[..24].concat());

    let mut rig = Rig::new("");
    let big = "b".repeat(3 << 20);
    let _ = rig.edit(insert("a"), Paste);
    let _ = rig.edit(insert(&big), Paste);
    assert_eq!(rig.history.entries.len(), 1, "the newest kept alone");
    let _ = rig.undo();
    assert_eq!(rig.text(), "a");
}

/// It allocates nothing until reserved or used, and clearing keeps what it
/// reserved.
#[test]
fn it_allocates_on_demand_and_keeps_its_capacity() {
    let mut history = TextHistory::new(HistoryLimits::DEFAULT);
    assert_eq!(
        (history.arena.capacity(), history.entries.capacity()),
        (0, 0)
    );
    history.reserve_first();
    let reserved = (history.arena.capacity(), history.entries.capacity());
    assert!(reserved.0 >= 256 && reserved.1 >= 16);
    history.clear();
    assert_eq!(
        (history.arena.capacity(), history.entries.capacity()),
        reserved
    );
}

/// A user who corrects one character over and over opens a group with each
/// key. A history with its room allocates for none of them, past its group
/// limit and through many compactions, also where a character is four bytes
/// long.
#[test]
fn correcting_one_character_over_and_over_never_grows_it() {
    for (before, typed) in [("", "e"), ("", "\u{1F600}"), ("abc", "\u{1F600}")] {
        let mut rig = Rig::new("Not");
        rig.history.reserve_first();
        rig.select(3, 3);
        // One-byte groups first, so the bytes meet the arena's end askew.
        for c in before.chars() {
            let _ = rig.edit(insert(c.encode_utf8(&mut [0; 4])), Paste);
        }
        let room = |rig: &Rig| (rig.history.arena.capacity(), rig.history.entries.capacity());
        let reserved = room(&rig);
        for _ in 0..2_000 {
            rig.typed(typed);
            rig.delete(EditDirection::Backward, 1);
        }
        assert_eq!(rig.history.entries.len(), 256, "each a group of its own");
        assert_eq!(room(&rig), reserved, "{before:?} {typed}");
        // The control: a longer text does.
        let _ = rig.edit(insert(&"x".repeat(reserved.0 + 1)), Paste);
        assert_ne!(room(&rig), reserved, "{before:?} {typed}");
    }
}

/// A history passes on its room and nothing of its text. One that a long
/// text made grow passes on nothing.
#[test]
fn a_history_passes_on_its_room_and_not_its_text() {
    const SECRET: &str = "correct horse";
    let mut rig = Rig::new("");
    assert!(rig.history.pass_on().is_none(), "it has none");
    rig.history.reserve_first();
    let room = (rig.history.arena.capacity(), rig.history.entries.capacity());
    rig.typed(SECRET);
    // Blurred: cleared, with the bytes still behind the arena's end.
    rig.history.clear();
    let mut next = rig.history.pass_on().expect("its storage");
    assert!(!rig.history.has_storage() && next.is_empty());
    assert_eq!((next.arena.capacity(), next.entries.capacity()), room);
    let behind = &next.arena.spare_capacity_mut()[..SECRET.len()];
    for byte in behind {
        // SAFETY: the typing above wrote these bytes, whatever `pass_on` did
        // to them since.
        assert_eq!(unsafe { byte.assume_init() }, 0);
    }

    rig.history.reserve_first();
    let _ = rig.edit(insert(&"x".repeat(100_000)), Paste);
    rig.history.clear();
    assert!(rig.history.pass_on().is_none());
    assert!(!rig.history.has_storage());
}

/// Select the whole text and paste `piece` over it.
fn replace_all(rig: &mut Rig, piece: &str) {
    let len = rig.text().len();
    rig.select(0, len);
    let _ = rig.edit(insert(piece), Paste);
}

/// Past its limits the history stops growing: its deque never holds more
/// than the group limit, and once its arena has grown to its high-water
/// mark, edits through many times the byte limit allocate nothing.
#[test]
fn the_history_stops_growing_past_its_limits() {
    let limits = HistoryLimits {
        groups: 16,
        bytes: 1 << 20,
    };
    let mut rig = Rig::with("", true, limits);
    rig.history.reserve_first();
    let groups = rig.history.entries.capacity();
    for _ in 0..100 {
        let _ = rig.edit(insert("ab"), Paste);
    }
    assert_eq!(rig.history.entries.len(), 16);
    assert_eq!(
        rig.history.entries.capacity(),
        groups,
        "never past the limit"
    );

    let limits = HistoryLimits {
        groups: 256,
        bytes: 64,
    };
    let mut rig = Rig::with("", true, limits);
    for k in 0..1_000 {
        replace_all(&mut rig, ["0123456789", "abcdefghij"][k % 2]);
    }
    let grown = (rig.history.arena.capacity(), rig.history.entries.capacity());
    for k in 0..10_000 {
        replace_all(&mut rig, ["0123456789", "abcdefghij"][k % 2]);
        rig.check();
    }
    assert_eq!(rig.history.entries.len(), 3);
    assert_eq!(
        (rig.history.arena.capacity(), rig.history.entries.capacity()),
        grown
    );
}

/// With default limits (256 groups) and one-byte groups, the arena compacts
/// once its dead prefix reaches half (at group 512), so group 513 does not
/// double the arena past twice the live bytes.
#[test]
fn single_byte_groups_compact_at_half_the_arena() {
    let limits = HistoryLimits::DEFAULT;
    let mut rig = Rig::with("", true, limits);
    rig.history.reserve_first();
    for k in 0..2 * usize::from(limits.groups) {
        let _ = rig.edit(insert(["a", "b"][k % 2]), Paste);
    }
    let grown = rig.history.arena.capacity();
    assert_eq!(rig.history.dead, 0, "compacted at half the arena");
    for k in 0..1_024 {
        let _ = rig.edit(insert(["a", "b"][k % 2]), Paste);
        rig.check();
    }
    assert_eq!(rig.history.arena.capacity(), grown);
}

/// What the random edits insert.
const PIECES: &[&str] = &[
    "a",
    "b",
    "word",
    " ",
    "\u{301}",
    "\u{1F600}",
    "\u{1F1FA}\u{1F1F8}",
    "\u{304B}",
    "\r\n",
    "\n",
    "x\u{308}",
];

/// Random edit `k` (4 to 13) on `buffer`: typing, a paste, a delete, a
/// selection, a composition step, an unmark or a program's text.
fn random_edit(
    k: usize,
    buffer: &EditBuffer,
    below: &mut impl FnMut(usize) -> usize,
) -> (Edit<'static>, UndoKind) {
    let piece = PIECES[below(PIECES.len())];
    let len = buffer.text().len();
    match k {
        4..=6 => (insert(piece), Typing),
        7 => (insert(piece), Paste),
        8 => {
            let dir = [EditDirection::Backward, EditDirection::Forward][below(2)];
            let unit = [EditUnit::Grapheme, EditUnit::Word][below(2)];
            (Edit::Delete { dir, unit }, Delete)
        }
        9 => {
            let (anchor, head) = (below(len + 1), below(len + 1));
            (Edit::SetSelection { anchor, head }, Typing)
        }
        10 | 11 => {
            let units = buffer.utf16_len() + 1;
            let replace =
                (below(4) == 0).then(|| Utf16Range::new(below(units) as u32, below(units) as u32));
            let text = if below(4) == 0 { "" } else { piece };
            let step = Edit::SetMarked {
                text,
                selected: Utf16Range::empty(0),
                clauses: &[],
                replace,
            };
            (step, Typing)
        }
        12 => (Edit::Unmark, Typing),
        _ => (Edit::SetText(piece), Typing),
    }
}

/// What the random edits expect: the texts the buffer held, oldest first,
/// the one it holds now, the ones undos left, and the model as the open
/// composition began, while the composition has made no group.
struct Model {
    texts: Vec<String>,
    now: usize,
    undone: Vec<usize>,
    composing: Option<(Vec<String>, usize)>,
}

impl Model {
    /// An undo lands on an earlier text the buffer held (any earlier one:
    /// the grouping tests pin each step's size), and an undo, a redo and
    /// an undo again land on the same text and selection.
    fn undo(&mut self, rig: &mut Rig, context: &str) {
        if rig.undo().is_none() {
            assert!(
                rig.history.tops().undo.is_none() || rig.buffer.marked().is_some(),
                "{context}"
            );
            return;
        }
        let landed = (rig.text().to_owned(), rig.selection());
        let _ = rig.redo().expect("an undo redoes");
        let _ = rig.undo().expect("and undoes again");
        assert_eq!(
            (rig.text(), rig.selection()),
            (landed.0.as_str(), landed.1),
            "{context}: undo, redo, undo"
        );
        let back = self.texts[..self.now]
            .iter()
            .rposition(|text| text == rig.text())
            .unwrap_or_else(|| panic!("{context}: {:?}", rig.text()));
        self.undone.push(self.now);
        self.now = back;
    }

    /// A redo lands on the text its undo left.
    fn redo(&mut self, rig: &mut Rig, context: &str) {
        if rig.redo().is_none() {
            assert!(
                self.undone.is_empty() || rig.buffer.marked().is_some(),
                "{context}"
            );
            return;
        }
        self.now = self.undone.pop().expect("a redo follows an undo");
        assert_eq!(rig.text(), self.texts[self.now], "{context}");
    }

    /// Only a new group drops what could be redone; an edit that changes
    /// no text opens none; a composition that made no group leaves the
    /// text as it began.
    fn edit(&mut self, rig: &mut Rig, edit: Edit<'_>, kind: UndoKind, context: &str) {
        let before = rig.text().to_owned();
        let (was_marked, stamp) = (rig.buffer.marked().is_some(), rig.newest);
        let _ = rig.edit(edit, kind);
        let marked = rig.buffer.marked().is_some();
        let grouped = rig.newest != stamp;
        if !was_marked && !marked && rig.text() == before {
            assert!(!grouped, "{context}: no change, no group");
        }
        if grouped {
            self.undone.clear();
            self.composing = None;
        } else if !was_marked && marked {
            self.composing = Some((self.texts.clone(), self.now));
        } else if was_marked
            && !marked
            && let Some((texts, now)) = self.composing.take()
        {
            if rig.text() == texts[now] {
                self.texts = texts;
                self.now = now;
                return;
            }
            assert!(self.undone.is_empty(), "{context}: joined after an undo");
        }
        if rig.text() != before {
            self.texts.truncate(self.now + 1);
            self.texts.push(rig.text().to_owned());
            self.now = self.texts.len() - 1;
        }
    }
}

/// Seeded random edits of every kind, compositions included, with undos,
/// redos and the app's steps between them, kept to `limits`, checked as
/// [`Model`] says. With `all_undone`, undoing it all brings back the
/// first text; redoing it all, the last.
fn random_edits(limits: HistoryLimits, all_undone: bool) {
    for seed in 1..=300_u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut below = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let made: String = (0..below(5)).map(|_| PIECES[below(PIECES.len())]).collect();
        let mut rig = Rig::with(&made, seed % 2 == 0, limits);
        // A single line folds its breaks as it takes the text.
        let start = rig.text().to_owned();
        let mut model = Model {
            texts: vec![start.clone()],
            now: 0,
            undone: Vec::new(),
            composing: None,
        };
        for step in 0..60 {
            let context = format!("seed {seed} step {step}");
            match below(14) {
                0 | 1 => model.undo(&mut rig, &context),
                2 => model.redo(&mut rig, &context),
                3 => rig.newest += 1,
                k => {
                    let (edit, kind) = random_edit(k, &rig.buffer, &mut below);
                    model.edit(&mut rig, edit, kind, &context);
                }
            }
            rig.check();
        }
        let _ = rig.edit(Edit::Unmark, Typing);
        let last = rig.text().to_owned();
        let mut undos = 0;
        while rig.undo().is_some() {
            undos += 1;
        }
        if all_undone {
            assert_eq!(rig.text(), start, "seed {seed}: all undone");
        }
        for _ in 0..undos {
            let _ = rig.redo().expect("each undo redoes");
        }
        assert_eq!(rig.text(), last, "seed {seed}: all redone");
    }
}

#[test]
fn random_edits_undo_to_earlier_texts() {
    let limits = HistoryLimits {
        groups: u16::MAX,
        bytes: u32::MAX,
    };
    random_edits(limits, true);
}

/// The same within 3 groups and 24 bytes, so eviction and the dead
/// prefix meet compositions, joins, undos and redos.
#[test]
fn random_edits_within_small_limits() {
    let limits = HistoryLimits {
        groups: 3,
        bytes: 24,
    };
    random_edits(limits, false);
}
