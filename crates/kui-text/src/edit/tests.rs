use std::ops::Range;

use kui_types::{EditDirection, EditUnit, MarkedClause, TextCommand, Utf16Range};

use super::{
    Applied, CaretMap, Change, Composition, Edit, EditBehavior, EditBuffer, PlainLine, Selection,
    Utf16Change, grapheme_starts, is_grapheme_boundary,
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

/// A single line's one-pass folding gives what two replaces give (CR LF
/// first, then each break), at the edges of a CR LF too.
#[test]
fn a_single_lines_breaks_fold_as_two_replaces_do() {
    for typed_text in [
        "\r\r\n",
        "\r\n\n",
        "\n\r",
        "\r\n\r\n",
        "a\r",
        "\r\na",
        "\u{2029}\r\n\u{85}",
        "é\rè\r\nê\u{2028}",
    ] {
        let mut buffer = EditBuffer::new(true);
        let _ = apply(&mut buffer, insert(typed_text));
        assert_eq!(buffer.text(), typed(typed_text, true), "{typed_text:?}");
    }
}

/// A single-line buffer turns every line and paragraph break into one
/// space; a multi-line one keeps them.
#[test]
fn a_single_line_turns_breaks_into_spaces() {
    let typed = "a\r\nb\nc\u{2028}d\u{2029}e\rf\u{85}g\u{B}h\u{C}i\u{1C}j\u{1E}k";
    let mut buffer = EditBuffer::new(true);
    let _ = apply(&mut buffer, insert(typed));
    assert_eq!(buffer.text(), "a b c d e f g h i j k");
    let _ = apply(&mut buffer, Edit::SetText(typed));
    assert_eq!(
        buffer.text(),
        "a b c d e f g h i j k",
        "a program's text too"
    );
    let _ = apply(&mut buffer, marked("x\ny", 3));
    assert_eq!(buffer.text(), "a b c d e f g h i j kx y", "marked text too");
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
    let unselected = [MarkedClause {
        selected: false,
        ..clauses[0]
    }];
    let narrower = [MarkedClause {
        range: Utf16Range::new(0, 1),
        selected: false,
    }];
    for clauses in [&unselected, &narrower] {
        let step = Edit::SetMarked {
            text: "ni",
            selected: Utf16Range::empty(1),
            clauses,
            replace: None,
        };
        let applied = apply(&mut buffer, step);
        assert!(
            applied.marked && !applied.text && !applied.selection,
            "{clauses:?}"
        );
        assert_eq!(buffer.clauses(), clauses);
    }
}

/// An empty insert in place of the whole marked text deletes it, as an
/// empty composition step does: a cancel. One that leaves some of it is a
/// commit.
#[test]
fn an_empty_insert_over_the_mark_cancels_it() {
    let mut buffer = EditBuffer::with_text("ab", true);
    let _ = apply(&mut buffer, marked("xy", 2));
    let applied = apply(&mut buffer, insert(""));
    assert_eq!((buffer.text(), buffer.marked()), ("ab", None));
    assert_eq!(applied.composition, Composition::Cancelled);
    assert!(applied.marked && applied.text);
    let _ = apply(&mut buffer, marked("xy", 2));
    let part = Edit::Insert {
        text: "",
        replace: Some(Utf16Range::new(2, 3)),
    };
    let applied = apply(&mut buffer, part);
    assert_eq!((buffer.text(), buffer.marked()), ("aby", None));
    assert_eq!(applied.composition, Composition::Committed);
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
    let _ = buffer.apply(Edit::SetSelection { anchor: 0, head: 0 }, &Wide);
    let _ = buffer.apply(moved(Left, Line, false), &Wide);
    assert_eq!(buffer.selection(), Selection::caret(0), "never forward");
    let delete = Edit::Delete {
        dir: Backward,
        unit: Line,
    };
    assert_eq!(buffer.apply(delete, &Wide), Applied::default());
    assert_eq!(buffer.text(), "a\u{1F600}b", "nothing ahead deleted");
}

/// Paragraph moves stop at each break, a CRLF whole; with the plain map a
/// multi-line buffer's line is the whole text.
#[test]
fn paragraph_moves_stop_at_breaks() {
    let text = "ab\r\ncd\nef\u{2029}gh\u{85}ij\u{1E}kl";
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
    assert_eq!(at(13, Forward, EditUnit::Paragraph), 14, "before U+0085");
    assert_eq!(at(17, Backward, EditUnit::Paragraph), 16, "after U+0085");
    assert_eq!(at(16, Forward, EditUnit::Paragraph), 18, "before U+001E");
    assert_eq!(at(20, Backward, EditUnit::Paragraph), 19, "after U+001E");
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

/// On the Mac an extending word move stops at the anchor rather than
/// crossing it: back a word then forward returns to the caret, either way
/// round. Elsewhere it crosses.
#[test]
fn a_word_extension_stops_at_the_anchor_on_the_mac() {
    assert_eq!(
        EditBehavior::NATIVE.extend_by_word_across_caret,
        !cfg!(target_os = "macos")
    );
    let with = |across: bool| {
        let mut buffer = caret_at("hello world foo", 9);
        buffer.set_behavior(EditBehavior::NATIVE.with_extend_by_word_across_caret(across));
        buffer
    };
    let mut buffer = with(false);
    let _ = apply(&mut buffer, moved(Left, Word, true));
    assert_eq!(buffer.selection(), Selection { anchor: 9, head: 6 });
    let _ = apply(&mut buffer, moved(Right, Word, true));
    assert_eq!(buffer.selection(), Selection::caret(9), "back to the caret");
    let _ = apply(&mut buffer, moved(Right, Word, true));
    assert_eq!(
        buffer.selection(),
        Selection {
            anchor: 9,
            head: 11
        }
    );
    let _ = apply(&mut buffer, moved(Left, Word, true));
    assert_eq!(buffer.selection(), Selection::caret(9), "and from ahead");

    let mut buffer = with(true);
    let _ = apply(&mut buffer, moved(Left, Word, true));
    let _ = apply(&mut buffer, moved(Right, Word, true));
    assert_eq!(
        buffer.selection(),
        Selection {
            anchor: 9,
            head: 11
        }
    );
}

/// A growing move to a paragraph's edge starts from the selection's near
/// end, over several paragraphs, and keeps the far end as the anchor;
/// a head-only one moves the head from where it is.
#[test]
fn a_paragraph_extension_grows_from_the_near_end() {
    let text = "ab\ncdef\ngh";
    let extend = |behavior: fn(EditBuffer) -> EditBuffer, anchor, head, dir| {
        let mut buffer = behavior(EditBuffer::with_text(text, false));
        let _ = apply(&mut buffer, Edit::SetSelection { anchor, head });
        let _ = apply(&mut buffer, moved(dir, EditUnit::Paragraph, true));
        buffer.selection()
    };
    assert_eq!(
        extend(growing, 1, 8, Backward),
        Selection { anchor: 8, head: 0 }
    );
    assert_eq!(
        extend(growing, 8, 4, Forward),
        Selection {
            anchor: 4,
            head: 10
        }
    );
    assert_eq!(
        extend(head_only, 1, 8, Backward),
        Selection { anchor: 1, head: 8 },
        "at a paragraph's start already"
    );
    assert_eq!(
        extend(head_only, 8, 4, Forward),
        Selection { anchor: 8, head: 7 }
    );
}

/// A host's range next to marked text grows to graphemes but stops at the
/// mark: the marked text survives, even inside a grapheme it joins, and a
/// range ending on the mark's end keeps what follows.
#[test]
fn a_range_next_to_the_mark_never_takes_it() {
    let range = |start, end| Some(Utf16Range::new(start, end));
    // Committed e and U+0308, then marked U+0301: one grapheme.
    let mut buffer = EditBuffer::with_text("e\u{308}", true);
    let _ = apply(&mut buffer, marked("\u{301}", 1));
    let mut insert_x = buffer.clone();
    let _ = apply(
        &mut insert_x,
        Edit::Insert {
            text: "X",
            replace: range(0, 1),
        },
    );
    assert_eq!(insert_x.text(), "X\u{301}", "the base only");
    let cancel = Edit::SetMarked {
        text: "",
        selected: Utf16Range::empty(0),
        clauses: &[],
        replace: range(0, 1),
    };
    let applied = apply(&mut buffer, cancel);
    assert_eq!(buffer.text(), "\u{301}");
    assert_eq!(applied.composition, Composition::Committed);

    // Marked a, then committed accents and b: one grapheme and a letter.
    let mut buffer = EditBuffer::with_text("\u{301}\u{301}b", true);
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 0, head: 0 });
    let _ = apply(&mut buffer, marked("a", 1));
    let mut over = buffer.clone();
    let _ = apply(
        &mut over,
        Edit::Insert {
            text: "X",
            replace: range(2, 3),
        },
    );
    assert_eq!(over.text(), "aXb", "grown back to the mark's end");
    let mut at = buffer.clone();
    let _ = apply(
        &mut at,
        Edit::Insert {
            text: "X",
            replace: range(2, 2),
        },
    );
    assert_eq!(at.text(), "aX\u{301}\u{301}b", "an empty range too");
    let step = Edit::SetMarked {
        text: "c",
        selected: Utf16Range::empty(1),
        clauses: &[],
        replace: range(0, 1),
    };
    let _ = apply(&mut buffer, step);
    assert_eq!(buffer.text(), "c\u{301}\u{301}b", "the mark's own end");

    // Marked conjoining jamo before a committed vowel and final.
    let mut buffer = EditBuffer::with_text("\u{1161}\u{11A8}", true);
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 0, head: 0 });
    let _ = apply(&mut buffer, marked("\u{1100}", 1));
    let _ = apply(
        &mut buffer,
        Edit::Insert {
            text: "X",
            replace: range(2, 3),
        },
    );
    assert_eq!(buffer.text(), "\u{1100}X");
}

/// One right-to-left line holding a left-to-right run.
struct RightToLeft;

impl CaretMap for RightToLeft {
    fn line(&self, text: &str, _at: usize) -> Range<usize> {
        0..text.len()
    }

    fn left_is_backward(&self, _text: &str, _at: usize) -> bool {
        true
    }

    fn line_left_is_backward(&self, _text: &str, _at: usize) -> bool {
        false
    }
}

/// In a right-to-left paragraph a move to a line's, a paragraph's or the
/// text's edge takes the paragraph's direction, not the run's: Cmd-Left
/// goes to the end, with Shift too.
#[test]
fn a_right_to_left_paragraph_turns_boundary_moves() {
    let text = "hello world";
    for unit in [Line, EditUnit::Paragraph, Document] {
        let mut buffer = growing(EditBuffer::with_text(text, false));
        let _ = buffer.apply(Edit::SetSelection { anchor: 3, head: 3 }, &RightToLeft);
        let _ = buffer.apply(moved(Left, unit, false), &RightToLeft);
        assert_eq!(buffer.selection(), Selection::caret(11), "{unit:?}");
        let _ = buffer.apply(moved(Right, unit, false), &RightToLeft);
        assert_eq!(buffer.selection(), Selection::caret(0), "{unit:?}");
        let _ = buffer.apply(Edit::SetSelection { anchor: 3, head: 5 }, &RightToLeft);
        let _ = buffer.apply(moved(Left, unit, true), &RightToLeft);
        assert_eq!(
            buffer.selection(),
            Selection {
                anchor: 3,
                head: 11
            },
            "{unit:?}"
        );
    }
    let mut buffer = EditBuffer::with_text(text, false);
    let _ = buffer.apply(Edit::SetSelection { anchor: 3, head: 3 }, &RightToLeft);
    let _ = buffer.apply(moved(Left, Grapheme, false), &RightToLeft);
    assert_eq!(
        buffer.selection(),
        Selection::caret(2),
        "the run's direction"
    );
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
    "\u{85}",
    "\u{B}",
    "\u{1C}",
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
        assert!(!text.contains(BREAKS), "{context}");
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

/// The mandatory line breaks (UAX #14's BK, CR, LF and NL) and the bidi
/// paragraph separators U+001C..=U+001E: none may stay in a single line.
const BREAKS: &[char] = &[
    '\n', '\r', '\u{B}', '\u{C}', '\u{1C}', '\u{1D}', '\u{1E}', '\u{85}', '\u{2028}', '\u{2029}',
];

/// `text` as a buffer of this kind takes it.
fn typed(text: &str, single: bool) -> String {
    if single {
        text.replace("\r\n", " ").replace(BREAKS, " ")
    } else {
        text.to_owned()
    }
}

/// The bytes an edit with `replace` replaces, by brute force: the host's
/// range clamped and taken the right way round; an end inside the marked
/// text (its ends included) on its scalar; any other grown outward to a
/// grapheme boundary but never across the mark; with no range, the marked
/// text, else the selection.
fn target_of(before: &EditBuffer, replace: Option<Utf16Range>) -> Range<usize> {
    let text = before.text();
    let marked = before.marked();
    let Some(range) = replace else {
        return marked.unwrap_or_else(|| before.selection().range());
    };
    let len = before.utf16_len();
    let (a, b) = (range.start.min(range.end), range.start.max(range.end));
    let inside = |at: usize| {
        marked
            .as_ref()
            .is_some_and(|m| (m.start..=m.end).contains(&at))
    };
    let bound = |at: usize| text.is_char_boundary(at) && is_grapheme_boundary(text, at);
    let floor = |at: usize| (0..=at).rev().find(|&at| bound(at));
    let ceil = |at: usize| (at..=text.len()).find(|&at| bound(at));
    let start = byte_of(text, (a as usize).min(len), false);
    let start = match &marked {
        _ if inside(start) => start,
        Some(m) if m.end < start => floor(start).unwrap_or(0).max(m.end),
        _ => floor(start).unwrap_or(0),
    };
    if a == b {
        return start..start;
    }
    let end = byte_of(text, (b as usize).min(len), true);
    let end = match &marked {
        _ if inside(end) => end,
        Some(m) if end < m.start => ceil(end).unwrap_or(text.len()).min(m.start),
        _ => ceil(end).unwrap_or(text.len()),
    };
    start..end.max(start)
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
    // Whether the edit's target covers the whole old composition.
    let covered = |replace| {
        before.marked().is_some_and(|m| {
            let target = target_of(before, replace);
            target.start <= m.start && m.end <= target.end
        })
    };
    let edge = match (before.marked().is_some(), after.marked().is_some(), edit) {
        (false, false, _) => Composition::None,
        (false, true, _) => Composition::Started,
        (
            true,
            false,
            Edit::SetMarked {
                text: "", replace, ..
            }
            | Edit::Insert { text: "", replace },
        ) if covered(replace) => Composition::Cancelled,
        (true, false, _) => Composition::Committed,
        (true, true, Edit::SetMarked { replace, .. }) if covered(replace) => Composition::None,
        (true, true, _) => Composition::Restarted,
    };
    assert_eq!(
        applied.composition, edge,
        "{context}: {edit:?} on {before:?}"
    );
    check_change(before, after, applied, context);
}

/// The change an edit reports: present exactly when the text changed, and
/// then the splice that turns the text before into the text after, in
/// bytes and in UTF-16 units counted by brute force.
fn check_change(before: &EditBuffer, after: &EditBuffer, applied: Applied, context: &str) {
    let (old, new) = (before.text(), after.text());
    let Some(change) = applied.change else {
        assert_eq!(old, new, "{context}: no change reported");
        return;
    };
    let at = change.at as usize;
    let (removed, inserted) = (change.removed as usize, change.inserted as usize);
    assert_ne!(old, new, "{context}: {change:?} on an unchanged text");
    assert_eq!(
        old.len() - removed + inserted,
        new.len(),
        "{context}: {change:?}"
    );
    assert_eq!(old[..at], new[..at], "{context}: {change:?}");
    assert_eq!(
        old[at + removed..],
        new[at + inserted..],
        "{context}: {change:?}"
    );
    let units = |text: &str| text.encode_utf16().count() as u32;
    assert_eq!(
        change.utf16,
        Utf16Change {
            at: units(&old[..at]),
            removed: units(&old[at..at + removed]),
            inserted: units(&new[at..at + inserted]),
        },
        "{context}: {change:?}"
    );
}

/// What an edit did, against the buffer before it: an insert or a marked
/// step replaces exactly the target [`target_of`] gives; a delete removes
/// the selection, or one run next to the caret; an extending move keeps
/// to the behaviour's rules.
fn check_text(before: &EditBuffer, after: &EditBuffer, edit: Edit<'_>, context: &str) {
    let single = before.is_single_line();
    let (old, new) = (before.text(), after.text());
    match edit {
        Edit::Insert { text, replace } | Edit::SetMarked { text, replace, .. } => {
            let target = target_of(before, replace);
            let want = format!(
                "{}{}{}",
                &old[..target.start],
                typed(text, single),
                &old[target.end..]
            );
            assert_eq!(new, want, "{context}: {edit:?} on {before:?}");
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
    check_extend(before, after, edit, context);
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

/// An extending move's rules, on unmarked text: a word move keeps the
/// anchor and, unless the behaviour lets it, never crosses it; a move to a
/// boundary that grows never shrinks the selection.
fn check_extend(before: &EditBuffer, after: &EditBuffer, edit: Edit<'_>, context: &str) {
    let Edit::Move {
        unit, extend: true, ..
    } = edit
    else {
        return;
    };
    if before.marked().is_some() {
        return;
    }
    let (was, now) = (before.selection(), after.selection());
    let behavior = before.behavior();
    if unit == Word && !behavior.extend_by_word_across_caret {
        let side = |head: usize| head.cmp(&was.anchor);
        assert_eq!(now.anchor, was.anchor, "{context}: {edit:?} on {before:?}");
        assert!(
            was.is_caret() || now.is_caret() || side(now.head) == side(was.head),
            "{context}: {edit:?} on {before:?}"
        );
    }
    if matches!(unit, Line | EditUnit::Paragraph | Document) && behavior.grow_selection_to_boundary
    {
        let (was, now) = (was.range(), now.range());
        assert!(
            now.start <= was.start && was.end <= now.end,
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
        buffer.set_behavior(
            EditBehavior::NATIVE
                .with_grow_selection_to_boundary(seed % 3 == 0)
                .with_extend_by_word_across_caret(seed / 2 % 2 == 0),
        );
        check(&buffer, &mut rng, &format!("seed {seed} start"));
        for step in 0..60 {
            let before = buffer.clone();
            let piece = random_text(&mut rng, 3);
            let clauses = [(); 2].map(|()| MarkedClause {
                range: random_range(&mut rng, &buffer),
                selected: rng.below(2) == 0,
            });
            let clauses = &clauses[..rng.below(3)];
            let edit = random_edit(&mut rng, &buffer, &piece, clauses);
            let applied = apply(&mut buffer, edit);
            // Cheap: a failure names the seed and the step, which replay it.
            let context = format!("seed {seed} step {step}");
            check(&buffer, &mut rng, &context);
            check_applied(&before, &buffer, applied, edit, &context);
            check_text(&before, &buffer, edit, &context);
        }
    }
}

/// One start per extended grapheme cluster (a letter and its combining
/// accent, a flag, an emoji joined by zero-width joiners, a CR LF are one
/// each), and the starts are exactly the buffer's grapheme boundaries
/// short of the text's end. Three rows are clusters only the extended
/// rules make (a spacing mark, a prepend, a conjunct): legacy clusters
/// split each.
#[test]
fn grapheme_starts_are_the_buffers_boundaries() {
    let cases: [(&str, &[usize]); 14] = [
        ("", &[]),
        ("a\u{e9}\u{1f600}b", &[0, 1, 3, 7]),
        ("e\u{301}x", &[0, 3]),
        ("\u{1f1fa}\u{1f1f8}!", &[0, 8]),
        ("\u{1f469}\u{200d}\u{1f469}\u{200d}\u{1f467}", &[0]),
        ("a\r\nb", &[0, 1, 3]),
        // Extended only: Thai SARA AM, a spacing mark, joins the letter
        // before it; the Arabic number sign, a prepend, the digit after
        // it; KA, VIRAMA and SSA are one conjunct.
        ("a\u{e33}", &[0]),
        ("\u{600}1", &[0]),
        ("\u{915}\u{94d}\u{937}", &[0]),
        // Three regional indicators are a flag and one alone; a lone one
        // is its own.
        ("\u{1f1fa}\u{1f1f8}\u{1f1eb}", &[0, 8]),
        ("\u{1f1fa}a", &[0, 4]),
        // A skin tone joins its emoji; Hangul L, V and T are one syllable;
        // a trailing zero-width joiner joins what it follows, not what
        // comes next.
        ("\u{1f44d}\u{1f3fd}", &[0]),
        ("\u{1100}\u{1161}\u{11a8}", &[0]),
        ("\u{1f469}\u{200d}!", &[0, 7]),
    ];
    for (text, starts) in cases {
        let got: Vec<usize> = grapheme_starts(text).collect();
        assert_eq!(got, starts, "{text:?}");
        for at in (0..text.len()).filter(|&at| text.is_char_boundary(at)) {
            assert_eq!(
                is_grapheme_boundary(text, at),
                got.contains(&at),
                "{text:?} at {at}"
            );
        }
    }
}

/// Each edit's change: the splice it made, in bytes and UTF-16 units, or
/// nothing for an edit that changed no text. A single line's folded break
/// counts as the space it became; an astral emoji is two units; a joined
/// family deleted as one grapheme is all its bytes.
#[test]
fn each_edit_reports_its_change() {
    let change = |at, removed, inserted, utf16: [u32; 3]| {
        Some(Change {
            at,
            removed,
            inserted,
            utf16: Utf16Change {
                at: utf16[0],
                removed: utf16[1],
                inserted: utf16[2],
            },
        })
    };
    let mut buffer = EditBuffer::with_text("\u{1F600}ab", true);
    let pasted = apply(&mut buffer, insert("x\r\ny"));
    assert_eq!(buffer.text(), "\u{1F600}abx y");
    assert_eq!(
        pasted.change,
        change(6, 0, 3, [4, 0, 3]),
        "the folded break"
    );
    let _ = apply(&mut buffer, Edit::SetSelection { anchor: 0, head: 4 });
    let typed = apply(&mut buffer, insert("\u{1F44D}\u{1F3FD}"));
    assert_eq!(typed.change, change(0, 4, 8, [0, 2, 4]), "over the emoji");
    for still in [
        Edit::Unmark,
        moved(Left, Grapheme, false),
        Edit::SetSelection { anchor: 1, head: 1 },
        Edit::SelectAll,
    ] {
        assert_eq!(apply(&mut buffer, still).change, None, "{still:?}");
    }

    let mut buffer = EditBuffer::with_text(&format!("a{FAMILY}"), true);
    let deleted = apply(
        &mut buffer,
        Edit::Delete {
            dir: Backward,
            unit: Grapheme,
        },
    );
    assert_eq!(
        deleted.change,
        change(1, 18, 0, [1, 8, 0]),
        "a joined family"
    );
    let marked = apply(&mut buffer, marked("\u{304B}", 1));
    assert_eq!(
        marked.change,
        change(1, 0, 3, [1, 0, 1]),
        "a composition's step"
    );
    let same = apply(&mut buffer, Edit::SetText("a\u{304B}"));
    assert_eq!(same.change, None, "the same text");
    let set = apply(&mut buffer, Edit::SetText(""));
    assert_eq!(set.change, change(0, 4, 0, [0, 2, 0]));
    let unchanged = apply(&mut buffer, insert(""));
    assert_eq!(unchanged.change, None, "nothing over nothing");
}
