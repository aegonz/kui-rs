use std::ops::Range;

use kui_types::{EditDirection, EditUnit, MarkedClause, TextCommand, Utf16Range};

use super::{
    Applied, CaretMap, Composition, Edit, EditBehavior, EditBuffer, PlainLine, Selection, is_break,
    is_grapheme_boundary,
};

use EditDirection::{Backward, Forward, Left, Right};
use EditUnit::{Document, Grapheme, Line, Word};

fn apply(buffer: &mut EditBuffer, edit: Edit<'_>) -> Applied {
    buffer.apply(edit, &PlainLine)
}

fn caret_at(text: &str, at: usize) -> EditBuffer {
    let mut buffer = EditBuffer::with_text(text, true);
    let _ = apply(
        &mut buffer,
        Edit::SetSelection {
            anchor: at,
            head: at,
        },
    );
    buffer
}

fn moved(dir: EditDirection, unit: EditUnit, extend: bool) -> Edit<'static> {
    Edit::Move { dir, unit, extend }
}

fn insert(text: &str) -> Edit<'_> {
    Edit::Insert {
        text,
        replace: None,
    }
}

fn marked(text: &str, at: u32) -> Edit<'_> {
    Edit::SetMarked {
        text,
        selected: Utf16Range::empty(at),
        clauses: &[],
        replace: None,
    }
}

const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";

/// A caret moves by a whole user-perceived character: a decomposed é, a
/// joined family, then a letter, back to the start.
#[test]
fn a_caret_moves_by_grapheme() {
    let text = format!("e\u{301}{FAMILY}x");
    let mut buffer = EditBuffer::with_text(&text, true);
    let mut stops = vec![buffer.selection().head];
    for _ in 0..4 {
        let _ = apply(&mut buffer, moved(Left, Grapheme, false));
        stops.push(buffer.selection().head);
    }
    assert_eq!(stops, [text.len(), text.len() - 1, 3, 0, 0]);
    let _ = apply(&mut buffer, moved(Right, Grapheme, false));
    assert_eq!(buffer.selection().head, 3);
}

/// Option-Arrow skips spaces and punctuation and stops at a word's edges,
/// from inside a word or between two.
#[test]
fn a_word_move_skips_spaces_and_punctuation() {
    let text = "Hello, world! foo";
    let mut buffer = EditBuffer::with_text(text, true);
    let mut back = Vec::new();
    for _ in 0..4 {
        let _ = apply(&mut buffer, moved(Left, Word, false));
        back.push(buffer.selection().head);
    }
    assert_eq!(back, [14, 7, 0, 0]);
    let mut forward = Vec::new();
    for _ in 0..4 {
        let _ = apply(&mut buffer, moved(Right, Word, false));
        forward.push(buffer.selection().head);
    }
    assert_eq!(forward, [5, 12, 17, 17]);
    let mut buffer = caret_at(text, 9);
    let _ = apply(&mut buffer, moved(Backward, Word, false));
    assert_eq!(buffer.selection().head, 7, "from inside a word");
    let mut buffer = caret_at(text, 9);
    let _ = apply(&mut buffer, moved(Forward, Word, false));
    assert_eq!(buffer.selection().head, 12, "to its end");
}

/// A plain arrow with a selection goes to the selection's edge; Shift
/// moves the head and keeps the anchor (head-only extending moves); Cmd
/// goes to the line's ends, and Home and End to the text's.
#[test]
fn arrows_collapse_extend_and_reach_the_ends() {
    let mut buffer = EditBuffer::with_text("abcdef", true);
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 2, head: 5 });
    let _ = apply(&mut buffer, moved(Left, Grapheme, false));
    assert_eq!(buffer.selection(), Selection::caret(2), "left edge");
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 5, head: 2 });
    let _ = apply(&mut buffer, moved(Right, Grapheme, false));
    assert_eq!(buffer.selection(), Selection::caret(5), "right edge");

    let mut buffer = head_only(caret_at("abcdef", 3));
    for _ in 0..2 {
        let _ = apply(&mut buffer, moved(Right, Grapheme, true));
    }
    assert_eq!(buffer.selection(), Selection { anchor: 3, head: 5 });
    for _ in 0..3 {
        let _ = apply(&mut buffer, moved(Left, Grapheme, true));
    }
    assert_eq!(buffer.selection(), Selection { anchor: 3, head: 2 });
    assert_eq!(buffer.selected_text(), "c");

    let _ = apply(&mut buffer, moved(Right, Line, true));
    assert_eq!(buffer.selection(), Selection { anchor: 3, head: 6 });
    let _ = apply(&mut buffer, moved(Backward, Document, false));
    assert_eq!(buffer.selection(), Selection::caret(0), "Home");
    let _ = apply(&mut buffer, moved(Forward, Document, true));
    assert_eq!(
        buffer.selection(),
        Selection { anchor: 0, head: 6 },
        "Shift-End"
    );
    let _ = apply(&mut buffer, moved(Left, Line, false));
    assert_eq!(buffer.selection(), Selection::caret(0), "Cmd-Left");
}

/// Backspace, Option-Backspace, Cmd-Backspace, Fn-Delete and
/// Option-Fn-Delete delete their units; a selection goes whole.
#[test]
fn deletes_take_their_unit_or_the_selection() {
    let text = format!("one two{FAMILY}");
    let mut buffer = EditBuffer::with_text(&text, true);
    let _ = apply(
        &mut buffer,
        Edit::Delete {
            dir: Backward,
            unit: Grapheme,
        },
    );
    assert_eq!(buffer.text(), "one two", "the family goes whole");
    let _ = apply(
        &mut buffer,
        Edit::Delete {
            dir: Backward,
            unit: Word,
        },
    );
    assert_eq!(buffer.text(), "one ");
    let mut buffer = caret_at("one two three", 7);
    let _ = apply(
        &mut buffer,
        Edit::Delete {
            dir: Backward,
            unit: Line,
        },
    );
    assert_eq!((buffer.text(), buffer.selection().head), (" three", 0));
    let _ = apply(
        &mut buffer,
        Edit::Delete {
            dir: Forward,
            unit: Grapheme,
        },
    );
    assert_eq!(buffer.text(), "three");
    let _ = apply(
        &mut buffer,
        Edit::Delete {
            dir: Forward,
            unit: Word,
        },
    );
    assert_eq!(buffer.text(), "");
    let mut buffer = EditBuffer::with_text("abcdef", true);
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 1, head: 4 });
    let applied = apply(
        &mut buffer,
        Edit::Delete {
            dir: Backward,
            unit: Word,
        },
    );
    assert_eq!(
        (buffer.text(), buffer.selection()),
        ("aef", Selection::caret(1))
    );
    assert!(applied.text && applied.selection);
    let mut buffer = caret_at("abc", 0);
    let applied = apply(
        &mut buffer,
        Edit::Delete {
            dir: Backward,
            unit: Grapheme,
        },
    );
    assert_eq!(applied, Applied::default(), "nothing before the start");
}

/// An insert replaces the selection, and the caret lands after it, past a
/// combining mark it joined.
#[test]
fn an_insert_replaces_the_selection_and_snaps_past_a_joined_mark() {
    let mut buffer = EditBuffer::with_text("abcd", true);
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 1, head: 3 });
    let applied = apply(&mut buffer, insert("XY"));
    assert_eq!(
        (buffer.text(), buffer.selection()),
        ("aXYd", Selection::caret(3))
    );
    assert!(applied.text && applied.selection && !applied.marked);
    let mut buffer = caret_at("\u{301}", 0);
    let _ = apply(&mut buffer, insert("e"));
    assert_eq!(
        buffer.selection(),
        Selection::caret(3),
        "past the mark e joined"
    );
}

/// A single-line buffer turns every line and paragraph break into one
/// space; a multi-line one keeps them.
#[test]
fn a_single_line_turns_breaks_into_spaces() {
    let typed = "a\r\nb\nc\u{2028}d\u{2029}e\rf";
    let mut buffer = EditBuffer::new(true);
    let _ = apply(&mut buffer, insert(typed));
    assert_eq!(buffer.text(), "a b c d e f");
    let _ = apply(&mut buffer, Edit::SetText(typed));
    assert_eq!(buffer.text(), "a b c d e f", "a program's text too");
    let _ = apply(&mut buffer, marked("x\ny", 3));
    assert_eq!(buffer.text(), "a b c d e fx y", "marked text too");
    let mut buffer = EditBuffer::new(false);
    let _ = apply(&mut buffer, insert(typed));
    assert_eq!(buffer.text(), typed);
}

/// Option-e then e: the accent is marked, then the composed letter is
/// inserted in its place, one composition from start to commit.
#[test]
fn a_dead_key_marks_then_commits() {
    let mut buffer = EditBuffer::with_text("caf", true);
    let applied = apply(&mut buffer, marked("\u{B4}", 1));
    assert_eq!(buffer.marked(), Some(3..5));
    assert_eq!(buffer.selection(), Selection::caret(5));
    assert_eq!(applied.composition, Composition::Started);
    let applied = apply(&mut buffer, insert("\u{E9}"));
    assert_eq!(buffer.text(), "caf\u{E9}");
    assert_eq!(
        (buffer.marked(), buffer.selection()),
        (None, Selection::caret(5))
    );
    assert_eq!(applied.composition, Composition::Committed);
}

/// An empty composition deletes the marked text, and nothing before it: a
/// combining mark marked after a base letter leaves the letter. Its marked
/// range starts at the scalar, inside the grapheme.
#[test]
fn a_cancel_deletes_only_the_marked_text() {
    let mut buffer = EditBuffer::with_text("ab", true);
    let _ = apply(&mut buffer, marked("k", 1));
    let applied = apply(&mut buffer, marked("", 0));
    assert_eq!(
        (buffer.text(), buffer.selection()),
        ("ab", Selection::caret(2))
    );
    assert_eq!(applied.composition, Composition::Cancelled);

    let mut buffer = EditBuffer::with_text("e", true);
    let _ = apply(&mut buffer, marked("\u{301}", 1));
    assert_eq!(
        buffer.marked(),
        Some(1..3),
        "on the scalar, inside the grapheme"
    );
    let _ = apply(&mut buffer, marked("", 0));
    assert_eq!(buffer.text(), "e");
}

/// A further composition step replaces the marked text, not the
/// selection; its selection is clamped to it (Pinyin sends units past its
/// end); its clauses are clamped too; the first step starts the
/// composition and the later ones do not.
#[test]
fn a_composition_replaces_its_marked_text() {
    let mut buffer = EditBuffer::with_text("x", true);
    let _ = apply(&mut buffer, marked("ni", 2));
    let clauses = [
        MarkedClause {
            range: Utf16Range::new(0, 1),
            selected: true,
        },
        MarkedClause {
            range: Utf16Range::new(1, 9),
            selected: false,
        },
    ];
    let edit = Edit::SetMarked {
        text: "\u{4F60}\u{597D}",
        selected: Utf16Range::new(9, 12),
        clauses: &clauses,
        replace: None,
    };
    let applied = apply(&mut buffer, edit);
    assert_eq!(buffer.text(), "x\u{4F60}\u{597D}");
    assert_eq!(buffer.marked(), Some(1..7));
    assert_eq!(
        buffer.selection(),
        Selection::caret(7),
        "clamped to its end"
    );
    assert_eq!(buffer.clauses()[1].range, Utf16Range::new(1, 2));
    assert_eq!(applied.composition, Composition::None);
    let applied = apply(&mut buffer, Edit::Unmark);
    assert_eq!((buffer.marked(), buffer.clauses().len()), (None, 0));
    assert_eq!(applied.composition, Composition::Committed);
}

/// Press-and-hold replaces the character before the caret through a
/// replacement range; a range that splits a grapheme grows outward, and an
/// empty one inside it snaps back and stays empty.
#[test]
fn replacement_ranges_snap_to_graphemes() {
    let mut buffer = caret_at("le", 2);
    let _ = apply(
        &mut buffer,
        Edit::Insert {
            text: "\u{E9}",
            replace: Some(Utf16Range::new(1, 2)),
        },
    );
    assert_eq!(buffer.text(), "l\u{E9}");

    let text = format!("a{FAMILY}b");
    let mut buffer = caret_at(&text, 0);
    let inside = Some(Utf16Range::new(2, 3));
    let _ = apply(
        &mut buffer,
        Edit::Insert {
            text: "X",
            replace: inside,
        },
    );
    assert_eq!(buffer.text(), "aXb", "the family goes whole");
    let mut buffer = caret_at(&text, 0);
    let empty = Some(Utf16Range::empty(4));
    let _ = apply(
        &mut buffer,
        Edit::Insert {
            text: "X",
            replace: empty,
        },
    );
    assert_eq!(
        buffer.text(),
        format!("aX{FAMILY}b"),
        "before it, deleting nothing"
    );
}

/// UTF-16 offsets convert both ways; one inside a surrogate pair rounds
/// down to a byte offset; ranges clamp to the text.
#[test]
fn utf16_offsets_convert_both_ways() {
    let buffer = EditBuffer::with_text("a\u{1F600}b", true);
    assert_eq!(buffer.utf16_len(), 4);
    assert_eq!(buffer.byte_offset(2), 1, "inside the pair");
    assert_eq!(buffer.byte_offset(3), 5);
    assert_eq!(buffer.byte_offset(99), 6);
    assert_eq!(buffer.utf16_offset(5), 3);
    assert_eq!(buffer.utf16_offset(3), 1, "inside the scalar");
    assert_eq!(buffer.byte_range(Utf16Range::new(2, 3)), 1..5);
    assert_eq!(buffer.utf16_range(1..5), Utf16Range::new(1, 3));
    assert_eq!(buffer.byte_range(Utf16Range::new(3, 40)), 5..6);
}

/// Any other edit while text is marked commits it first, a move, a
/// delete, a click, Select All and a program's text alike.
#[test]
fn another_edit_commits_the_marked_text_first() {
    let edits = [
        moved(Left, Grapheme, false),
        Edit::Delete {
            dir: Backward,
            unit: Grapheme,
        },
        Edit::SetSelection { anchor: 0, head: 0 },
        Edit::SelectAll,
        Edit::SetText("new"),
    ];
    for edit in edits {
        let mut buffer = EditBuffer::with_text("ab", true);
        let _ = apply(&mut buffer, marked("k", 1));
        let applied = apply(&mut buffer, edit);
        assert_eq!(buffer.marked(), None, "{edit:?}");
        assert_eq!(applied.composition, Composition::Committed, "{edit:?}");
    }
    let mut buffer = EditBuffer::with_text("ab", true);
    let _ = apply(&mut buffer, marked("k", 1));
    let _ = apply(
        &mut buffer,
        Edit::Delete {
            dir: Backward,
            unit: Grapheme,
        },
    );
    assert_eq!(buffer.text(), "ab", "the committed k is the one deleted");
}

/// A program's text keeps the selection where it can, clamped to the new
/// text and snapped onto its graphemes; Select All selects it all.
#[test]
fn a_programs_text_clamps_the_selection() {
    let mut buffer = EditBuffer::with_text("hello world", true);
    let _ = apply(&mut buffer, Edit::SelectAll);
    assert_eq!(
        buffer.selection(),
        Selection {
            anchor: 0,
            head: 11
        }
    );
    let _ = apply(&mut buffer, Edit::SetText("hi"));
    assert_eq!(buffer.selection(), Selection { anchor: 0, head: 2 });
    let mut buffer = caret_at("abc", 1);
    let _ = apply(&mut buffer, Edit::SetText("e\u{301}"));
    assert_eq!(
        buffer.selection(),
        Selection::caret(0),
        "inside the grapheme"
    );
}

/// A key's command becomes the edit it names.
#[test]
fn a_command_becomes_its_edit() {
    let command = TextCommand::Move {
        dir: Left,
        unit: Word,
        extend: true,
    };
    assert_eq!(Edit::from_command(command), Some(moved(Left, Word, true)));
    assert_eq!(
        Edit::from_command(TextCommand::Delete {
            dir: Forward,
            unit: Grapheme
        }),
        Some(Edit::Delete {
            dir: Forward,
            unit: Grapheme
        })
    );
    assert_eq!(
        Edit::from_command(TextCommand::SelectAll),
        Some(Edit::SelectAll)
    );
}

/// Head-only extending moves: the behaviour off the Mac.
fn head_only(mut buffer: EditBuffer) -> EditBuffer {
    buffer.set_behavior(EditBehavior::NATIVE.with_grow_selection_to_boundary(false));
    buffer
}

/// Growing extending moves: the Mac's behaviour.
fn growing(mut buffer: EditBuffer) -> EditBuffer {
    buffer.set_behavior(EditBehavior::NATIVE.with_grow_selection_to_boundary(true));
    buffer
}

/// On the Mac, Shift with Cmd-Arrow, Home or End grows the selection to
/// the boundary and keeps its far end as the anchor, so Shift-Cmd-Left
/// then Shift-Cmd-Right selects the line; elsewhere it moves the head
/// alone. A word or character move moves the head alone either way.
#[test]
fn an_extending_move_to_a_boundary_grows_on_the_mac() {
    assert_eq!(
        EditBehavior::NATIVE.grow_selection_to_boundary,
        cfg!(target_os = "macos")
    );
    let text = "hello world foo";
    let select = |mut buffer: EditBuffer| {
        let _ = apply(
            &mut buffer,
            Edit::SetSelection {
                anchor: 5,
                head: 10,
            },
        );
        buffer
    };
    let mut buffer = select(growing(EditBuffer::with_text(text, true)));
    let _ = apply(&mut buffer, moved(Left, Line, true));
    assert_eq!(
        buffer.selection(),
        Selection {
            anchor: 10,
            head: 0
        }
    );
    let _ = apply(&mut buffer, moved(Right, Line, true));
    assert_eq!(
        buffer.selection(),
        Selection {
            anchor: 0,
            head: 15
        }
    );
    let mut buffer = select(growing(EditBuffer::with_text(text, true)));
    let _ = apply(&mut buffer, moved(Backward, Document, true));
    assert_eq!(
        buffer.selection(),
        Selection {
            anchor: 10,
            head: 0
        },
        "Shift-Home"
    );
    let mut buffer = select(growing(EditBuffer::with_text(text, true)));
    let _ = apply(&mut buffer, moved(Left, Word, true));
    assert_eq!(
        buffer.selection(),
        Selection { anchor: 5, head: 6 },
        "a word"
    );

    let mut buffer = select(head_only(EditBuffer::with_text(text, true)));
    let _ = apply(&mut buffer, moved(Left, Line, true));
    assert_eq!(buffer.selection(), Selection { anchor: 5, head: 0 });
    let _ = apply(&mut buffer, moved(Right, Line, true));
    assert_eq!(
        buffer.selection(),
        Selection {
            anchor: 5,
            head: 15
        }
    );
}

/// A replacement range that names the marked text, with the mark inside a
/// grapheme (a combining mark marked after a committed base), rounds to
/// scalars inside the mark: the base survives a further step, a commit and
/// a cancel.
#[test]
fn a_replacement_inside_the_mark_keeps_the_committed_base() {
    let replace = Some(Utf16Range::new(1, 2));
    let edits = [
        (
            Edit::SetMarked {
                text: "\u{308}",
                selected: Utf16Range::empty(1),
                clauses: &[],
                replace,
            },
            "e\u{308}",
        ),
        (
            Edit::Insert {
                text: "\u{301}",
                replace,
            },
            "e\u{301}",
        ),
        (
            Edit::SetMarked {
                text: "",
                selected: Utf16Range::empty(0),
                clauses: &[],
                replace,
            },
            "e",
        ),
    ];
    for (edit, want) in edits {
        let mut buffer = EditBuffer::with_text("e", true);
        let _ = apply(&mut buffer, marked("\u{301}", 1));
        let _ = apply(&mut buffer, edit);
        assert_eq!(buffer.text(), want, "{edit:?}");
    }
    let mut buffer = EditBuffer::with_text("ae", true);
    let _ = apply(&mut buffer, marked("\u{301}", 1));
    let whole = Some(Utf16Range::new(1, 3));
    let _ = apply(
        &mut buffer,
        Edit::Insert {
            text: "X",
            replace: whole,
        },
    );
    assert_eq!(buffer.text(), "aX", "a range that names the base takes it");
}

/// A composition put elsewhere while one is marked leaves the old one as
/// typed text: a commit and a new start (Restarted); a cancel elsewhere
/// commits the old one.
#[test]
fn a_composition_elsewhere_commits_the_old_one() {
    let mut buffer = EditBuffer::with_text("abcdef", true);
    let _ = apply(&mut buffer, marked("XY", 2));
    let elsewhere = Edit::SetMarked {
        text: "Q",
        selected: Utf16Range::empty(1),
        clauses: &[],
        replace: Some(Utf16Range::new(0, 2)),
    };
    let applied = apply(&mut buffer, elsewhere);
    assert_eq!(buffer.text(), "QcdefXY");
    assert_eq!(buffer.marked(), Some(0..1));
    assert_eq!(applied.composition, Composition::Restarted);
    let cancel = Edit::SetMarked {
        text: "",
        selected: Utf16Range::empty(0),
        clauses: &[],
        replace: Some(Utf16Range::new(6, 7)),
    };
    let applied = apply(&mut buffer, cancel);
    assert_eq!((buffer.text(), buffer.marked()), ("QcdefX", None));
    assert_eq!(applied.composition, Composition::Committed);
}

/// The same composition step sent twice changes nothing the second time:
/// the flags are exact.
#[test]
fn an_unchanged_composition_reports_no_change() {
    let clauses = [MarkedClause {
        range: Utf16Range::new(0, 2),
        selected: true,
    }];
    let step = Edit::SetMarked {
        text: "ni",
        selected: Utf16Range::empty(2),
        clauses: &clauses,
        replace: None,
    };
    let mut buffer = EditBuffer::with_text("", true);
    let first = apply(&mut buffer, step);
    assert!(first.text && first.marked && first.selection);
    let again = apply(&mut buffer, step);
    assert_eq!(again, Applied::default());
    let moved_caret = Edit::SetMarked {
        text: "ni",
        selected: Utf16Range::empty(1),
        clauses: &clauses,
        replace: None,
    };
    let applied = apply(&mut buffer, moved_caret);
    assert!(applied.selection && !applied.marked && !applied.text);
}

/// A two-line map whose second line holds a right-to-left run, inside a
/// left-to-right paragraph.
struct Shaped;

impl CaretMap for Shaped {
    fn line(&self, text: &str, at: usize) -> Range<usize> {
        if at < 6 { 0..6 } else { 6..text.len() }
    }

    fn left_is_backward(&self, _text: &str, at: usize) -> bool {
        !(8..11).contains(&at)
    }

    fn line_left_is_backward(&self, _text: &str, _at: usize) -> bool {
        true
    }
}

/// A shaped map's lines bound Cmd-Arrow; its run direction turns a
/// character move inside a right-to-left run, but not a move to a line's
/// end; a selection's collapse keeps the direction read at its head.
#[test]
fn a_shaped_map_answers_lines_and_directions() {
    let text = "hello world";
    let mut buffer = EditBuffer::with_text(text, false);
    let mut at = |from: usize, edit: Edit<'static>| {
        let _ = buffer.apply(
            Edit::SetSelection {
                anchor: from,
                head: from,
            },
            &Shaped,
        );
        let _ = buffer.apply(edit, &Shaped);
        buffer.selection()
    };
    assert_eq!(
        at(8, moved(Left, Line, false)),
        Selection::caret(6),
        "line 2"
    );
    assert_eq!(
        at(2, moved(Right, Line, false)),
        Selection::caret(6),
        "line 1"
    );
    assert_eq!(
        at(9, moved(Left, Grapheme, false)),
        Selection::caret(10),
        "rtl"
    );
    assert_eq!(
        at(9, moved(Right, Grapheme, false)),
        Selection::caret(8),
        "rtl"
    );
    assert_eq!(at(9, moved(Left, Line, false)), Selection::caret(6), "base");
    let mut buffer = EditBuffer::with_text(text, false);
    let _ = buffer.apply(Edit::SetSelection { anchor: 9, head: 2 }, &Shaped);
    let _ = buffer.apply(moved(Right, Word, false), &Shaped);
    assert_eq!(buffer.selection(), Selection::caret(11), "forward from 9");
}

/// A map that answers past the text moves the caret no further than its
/// end.
#[test]
fn a_map_past_the_text_is_clamped() {
    struct Wide;
    impl CaretMap for Wide {
        fn line(&self, _text: &str, _at: usize) -> Range<usize> {
            7..99
        }
        fn left_is_backward(&self, _text: &str, _at: usize) -> bool {
            true
        }
        fn line_left_is_backward(&self, _text: &str, _at: usize) -> bool {
            true
        }
    }
    let mut buffer = EditBuffer::with_text("a\u{1F600}b", false);
    let _ = buffer.apply(Edit::SetSelection { anchor: 0, head: 0 }, &Wide);
    let _ = buffer.apply(moved(Right, Line, false), &Wide);
    assert_eq!(buffer.selection(), Selection::caret(6));
    let _ = buffer.apply(moved(Left, Line, false), &Wide);
    assert_eq!(buffer.selection(), Selection::caret(6), "7 is past the end");
}

/// Paragraph moves stop at each break, a CRLF whole; with the plain map a
/// multi-line buffer's line is the whole text.
#[test]
fn paragraph_moves_stop_at_breaks() {
    let text = "ab\r\ncd\nef\u{2029}gh";
    let mut buffer = EditBuffer::with_text(text, false);
    let mut at = |from: usize, dir: EditDirection, unit: EditUnit| {
        let _ = apply(
            &mut buffer,
            Edit::SetSelection {
                anchor: from,
                head: from,
            },
        );
        let _ = apply(&mut buffer, moved(dir, unit, false));
        buffer.selection().head
    };
    assert_eq!(at(5, Backward, EditUnit::Paragraph), 4);
    assert_eq!(at(5, Forward, EditUnit::Paragraph), 6);
    assert_eq!(at(0, Forward, EditUnit::Paragraph), 2, "before the CRLF");
    assert_eq!(at(8, Forward, EditUnit::Paragraph), 9);
    assert_eq!(at(13, Backward, EditUnit::Paragraph), 12, "after U+2029");
    assert_eq!(at(5, Backward, Line), 0, "the plain map's one line");
}

/// A position inside a scalar grows a range outward, never inward: a
/// selection set or clamped there, and a UTF-16 range whose end is inside
/// a surrogate pair, walked from either side.
#[test]
fn a_range_end_inside_a_scalar_grows_outward() {
    let mut buffer = EditBuffer::with_text("a\u{1F600}b", true);
    let mut select = |anchor, head| {
        let _ = apply(&mut buffer, Edit::SetSelection { anchor, head });
        buffer.selection()
    };
    assert_eq!(select(1, 2), Selection { anchor: 1, head: 5 });
    assert_eq!(select(0, 2), Selection { anchor: 0, head: 5 });
    // The bookmarks sit at the caret: the walk to the pair starts before
    // it, then after it.
    let _ = select(0, 0);
    assert_eq!(
        buffer.byte_range(Utf16Range::new(1, 2)),
        1..5,
        "from before"
    );
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 6, head: 6 });
    assert_eq!(buffer.byte_range(Utf16Range::new(1, 2)), 1..5, "from after");
    let reversed = Utf16Range { start: 3, end: 1 };
    assert_eq!(
        buffer.byte_range(reversed),
        1..5,
        "taken the right way round"
    );
    let mut buffer = EditBuffer::with_text("ab", true);
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 0, head: 1 });
    let _ = apply(&mut buffer, Edit::SetText("\u{E9}"));
    assert_eq!(buffer.selection(), Selection { anchor: 0, head: 2 });
    let mut buffer = EditBuffer::new(true);
    let half = Edit::SetMarked {
        text: "\u{1F600}",
        selected: Utf16Range::new(0, 1),
        clauses: &[],
        replace: None,
    };
    let _ = apply(&mut buffer, half);
    assert_eq!(
        buffer.selection(),
        Selection { anchor: 0, head: 4 },
        "marked"
    );
}

/// A word move never stops inside a grapheme where a word bound falls
/// inside one: a spacing mark, a prepended mark.
#[test]
fn word_moves_never_split_a_grapheme() {
    for (text, from, forward, want) in [
        ("a\u{E33}", 0, true, 4),
        ("a\u{E33}", 4, false, 0),
        (" \u{600}a", 4, false, 1),
        ("a\u{600}!", 0, true, 4),
    ] {
        let mut buffer = caret_at(text, from);
        let dir = if forward { Forward } else { Backward };
        let _ = apply(&mut buffer, moved(dir, Word, false));
        assert_eq!(buffer.selection().head, want, "{text:?} from {from}");
        assert!(is_grapheme_boundary(text, buffer.selection().head));
    }
}

/// A seeded generator: the property runs below need no new dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn pick<T: Copy>(&mut self, of: &[T]) -> T {
        of[self.below(of.len())]
    }
}

/// Pieces that make grapheme, word and UTF-16 bounds hard: combining
/// marks, joiners, a joined family, flags, a skin tone, precomposed and
/// conjoining Hangul, CJK, astral emoji, a spacing mark, a prepended mark,
/// spaces, punctuation and breaks.
const PIECES: &[&str] = &[
    "a",
    "e",
    "\u{301}",
    "\u{200D}",
    FAMILY,
    "\u{1F1FA}\u{1F1F8}",
    "\u{1F1EB}",
    "\u{1F44D}\u{1F3FD}",
    "\u{D55C}",
    "\u{1100}\u{1161}\u{11A8}",
    "\u{65E5}\u{672C}",
    "\u{E33}",
    "\u{600}",
    " ",
    ",",
    "\r\n",
    "\r",
    "\n",
    "\u{2029}",
    "word",
    "x\u{308}",
    "\u{1F600}",
];

fn random_text(rng: &mut Rng, pieces: usize) -> String {
    (0..rng.below(pieces + 1))
        .map(|_| rng.pick(PIECES))
        .collect()
}

fn random_range(rng: &mut Rng, buffer: &EditBuffer) -> Utf16Range {
    let units = buffer.utf16_len() + 3;
    Utf16Range::new(rng.below(units) as u32, rng.below(units) as u32)
}

const DIRECTIONS: [EditDirection; 4] = [Backward, Forward, Left, Right];
const UNITS: [EditUnit; 5] = [Grapheme, Word, Line, EditUnit::Paragraph, Document];

/// The brute-force UTF-16 offset of `byte`.
fn units_to(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

/// The brute-force byte offset of `units`, clamped, rounded down inside a
/// surrogate pair, or up when `up`.
fn byte_of(text: &str, units: usize, up: bool) -> usize {
    let mut seen = 0;
    for (byte, c) in text.char_indices() {
        if seen >= units || (seen + c.len_utf16() > units && !up) {
            return byte;
        }
        seen += c.len_utf16();
    }
    text.len()
}

/// Every invariant of the buffer, after any edit.
fn check(buffer: &EditBuffer, rng: &mut Rng, context: &str) {
    let text = buffer.text();
    let selection = buffer.selection();
    assert_eq!(buffer.utf16_len(), text.encode_utf16().count(), "{context}");
    for mark in buffer.marks {
        assert!(text.is_char_boundary(mark.byte), "{context}: {mark:?}");
        assert_eq!(mark.utf16, units_to(text, mark.byte), "{context}: {mark:?}");
    }
    for at in [selection.anchor, selection.head] {
        assert!(text.is_char_boundary(at), "{context}: {selection:?}");
    }
    if let Some(marked) = buffer.marked() {
        assert!(!marked.is_empty() && marked.end <= text.len(), "{context}");
        assert!(text.is_char_boundary(marked.start), "{context}");
        assert!(text.is_char_boundary(marked.end), "{context}");
        let range = selection.range();
        assert!(
            marked.start <= range.start && range.end <= marked.end,
            "{context}"
        );
        let units = units_to(text, marked.end) - units_to(text, marked.start);
        for clause in buffer.clauses() {
            assert!(clause.range.end as usize <= units, "{context}");
        }
    } else {
        assert!(buffer.clauses().is_empty(), "{context}");
        for at in [selection.anchor, selection.head] {
            assert!(is_grapheme_boundary(text, at), "{context}: {selection:?}");
        }
    }
    if buffer.is_single_line() {
        assert!(!text.contains(is_break), "{context}");
    }
    check_conversions(buffer, rng, context);
}

/// Random conversions against brute force: offsets both ways, and a range
/// covering at least its scalars, on grapheme boundaries.
fn check_conversions(buffer: &EditBuffer, rng: &mut Rng, context: &str) {
    let text = buffer.text();
    let len = buffer.utf16_len();
    for _ in 0..4 {
        let units = rng.below(len + 2);
        let want = byte_of(text, units.min(len), false);
        assert_eq!(buffer.byte_offset(units), want, "{context}: {units}");
        let byte = rng.below(text.len() + 1);
        if text.is_char_boundary(byte) {
            assert_eq!(buffer.utf16_offset(byte), units_to(text, byte), "{context}");
        }
        let range = random_range(rng, buffer);
        let bytes = buffer.byte_range(range);
        assert!(
            is_grapheme_boundary(text, bytes.start),
            "{context}: {range:?}"
        );
        assert!(
            is_grapheme_boundary(text, bytes.end),
            "{context}: {range:?}"
        );
        if range.is_empty() {
            assert!(bytes.is_empty(), "{context}: {range:?}");
        } else {
            let start = byte_of(text, (range.start as usize).min(len), false);
            let end = byte_of(text, (range.end as usize).min(len), true);
            assert!(
                bytes.start <= start && end <= bytes.end,
                "{context}: {range:?}"
            );
        }
    }
}

/// `text` as a buffer of this kind takes it.
fn typed(text: &str, single: bool) -> String {
    if single {
        text.replace("\r\n", " ").replace(is_break, " ")
    } else {
        text.to_owned()
    }
}

/// What an edit's flags and its composition edge say, against the
/// buffers before and after it.
fn check_applied(
    before: &EditBuffer,
    after: &EditBuffer,
    applied: Applied,
    edit: Edit<'_>,
    context: &str,
) {
    assert_eq!(
        applied.text,
        after.text() != before.text(),
        "{context}: {edit:?} on {before:?}"
    );
    assert_eq!(
        applied.selection,
        after.selection() != before.selection(),
        "{context}: {edit:?} on {before:?}"
    );
    let marked = after.marked() != before.marked() || after.clauses() != before.clauses();
    assert_eq!(applied.marked, marked, "{context}: {edit:?} on {before:?}");
    let edges: &[Composition] = match (before.marked().is_some(), after.marked().is_some()) {
        (false, false) => &[Composition::None],
        (false, true) => &[Composition::Started],
        (true, false) => &[Composition::Committed, Composition::Cancelled],
        (true, true) => &[Composition::None, Composition::Restarted],
    };
    assert!(
        edges.contains(&applied.composition),
        "{context}: {edit:?} on {before:?}: {applied:?}"
    );
}

/// What an edit did to the text, against the buffer before it: an insert
/// or a marked step replaces exactly its target; an end of the target
/// inside marked text sits on the scalar the host named; a delete removes
/// the selection, or one run next to the caret.
fn check_text(before: &EditBuffer, after: &EditBuffer, edit: Edit<'_>, context: &str) {
    let single = before.is_single_line();
    let (old, new) = (before.text(), after.text());
    match edit {
        Edit::Insert { text, replace } | Edit::SetMarked { text, replace, .. } => {
            let target = before.target(replace);
            let want = format!(
                "{}{}{}",
                &old[..target.start],
                typed(text, single),
                &old[target.end..]
            );
            assert_eq!(new, want, "{context}: {edit:?} on {before:?}");
            if let (Some(range), Some(marked)) = (replace, before.marked()) {
                let len = before.utf16_len();
                let start = byte_of(old, (range.start as usize).min(len), false);
                if marked.contains(&start) {
                    assert_eq!(target.start, start, "{context}: {edit:?} on {before:?}");
                }
            }
        }
        Edit::Delete { .. } if before.marked().is_none() => {
            let selection = before.selection();
            let gone = old.len() - new.len();
            if selection.is_caret() {
                let at = selection.head;
                // `old` with `a..b` cut out, when both are scalar bounds.
                let cut = |a: usize, b: usize| Some(format!("{}{}", old.get(..a)?, old.get(b..)?));
                let back = at.checked_sub(gone).and_then(|a| cut(a, at));
                let ahead = cut(at, at + gone);
                let back_ok = back.as_deref() == Some(new);
                assert!(
                    back_ok || ahead.as_deref() == Some(new),
                    "{context}: {edit:?} on {before:?}"
                );
            } else {
                let range = selection.range();
                assert_eq!(
                    new,
                    format!("{}{}", &old[..range.start], &old[range.end..]),
                    "{context}: {edit:?} on {before:?}"
                );
            }
        }
        _ => {}
    }
    if let Edit::SetMarked { text, .. } = edit
        && !text.is_empty()
    {
        let marked = after.marked().expect("marked");
        assert_eq!(
            &new[marked],
            typed(text, single),
            "{context}: {edit:?} on {before:?}"
        );
    }
}

/// One random edit on `buffer`.
fn random_edit<'a>(
    rng: &mut Rng,
    buffer: &EditBuffer,
    piece: &'a str,
    clauses: &'a [MarkedClause],
) -> Edit<'a> {
    let replace = (rng.below(3) == 0).then(|| random_range(rng, buffer));
    match rng.below(9) {
        0 => Edit::Insert {
            text: piece,
            replace,
        },
        1 => Edit::SetMarked {
            text: piece,
            selected: random_range(rng, buffer),
            clauses,
            replace,
        },
        2 => Edit::Unmark,
        3 => Edit::Delete {
            dir: rng.pick(&DIRECTIONS),
            unit: rng.pick(&UNITS),
        },
        4 | 5 => Edit::Move {
            dir: rng.pick(&DIRECTIONS),
            unit: rng.pick(&UNITS),
            extend: rng.below(2) == 0,
        },
        6 => Edit::SetSelection {
            anchor: rng.below(buffer.text().len() + 3),
            head: rng.below(buffer.text().len() + 3),
        },
        7 => Edit::SelectAll,
        _ => Edit::SetText(piece),
    }
}

/// Seeded random edits over hard strings keep every invariant (UTF-16
/// length and bookmarks exact, the selection on graphemes or inside marked
/// text on scalars, clauses inside the mark, no break in a single line,
/// conversions as brute force gives them), report exactly what changed
/// and the composition edge crossed, and change exactly the text they
/// name. Both behaviours run, single and multi-line.
#[test]
fn random_edits_keep_every_invariant() {
    for seed in 1..=400_u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let start = random_text(&mut rng, 6);
        let mut buffer = EditBuffer::with_text(&start, seed % 2 == 0);
        buffer.set_behavior(EditBehavior::NATIVE.with_grow_selection_to_boundary(seed % 3 == 0));
        check(&buffer, &mut rng, &format!("seed {seed} start"));
        for step in 0..60 {
            let before = buffer.clone();
            let piece = random_text(&mut rng, 3);
            let clauses = [MarkedClause {
                range: random_range(&mut rng, &buffer),
                selected: true,
            }];
            let edit = random_edit(&mut rng, &buffer, &piece, &clauses);
            let applied = apply(&mut buffer, edit);
            // Cheap: a failure names the seed and the step, which replay it.
            let context = format!("seed {seed} step {step}");
            check(&buffer, &mut rng, &context);
            check_applied(&before, &buffer, applied, edit, &context);
            check_text(&before, &buffer, edit, &context);
        }
    }
}
