//! The frames of `kui-render-bench ab`'s and perfcheck's
//! `widgets/field_type_2k`, `widgets/field_group_2k` and
//! `widgets/field_undo_2k` (design 2.1 §5.2): a keystroke, or an Undo and a
//! Redo, in a focused text field with its undo history at its bound; and
//! of `widgets/field_history_2k`, that history's own steps with no window
//! ([`HistoryStepLoad`]). Not API.
//!
//! A single-line field holds 2,048 bytes of words, with the focus and its
//! caret at the end. Each frame is one step ([`FieldStep`]), so the text is
//! 2,048 to 2,064 bytes:
//! - `field_type_2k`: a keystroke, down and up: [`RUN`] "x"s typed, then as
//!   many Backspaces, and again. Typing in runs times the common keystroke,
//!   one that goes on with what the keystroke before it did (an undo
//!   history's join); a run's first keystroke, one frame in [`RUN`], opens
//!   a group.
//! - `field_group_2k`: "x" and a Backspace in turn, so each keystroke opens
//!   an undo group, with its stamp and its report to the window, and drops
//!   the history's oldest: the costliest plain keystroke. Its bar (design
//!   2.1 §5.2): at most twice `field_type_2k`'s instructions.
//! - `field_undo_2k`: the Edit menu's Undo and Redo in turn, of the newest
//!   group, a run of [`RUN`] Backspaces: the run's "x"s come back and go.
//!
//! What a frame times: the key's dispatch to the focused field, the splice,
//! the caret stops, the scroll, and the field's Paint and Props. Not
//! shaping: the frames make [`RUN`] + 1 texts, all in the shape cache after
//! the first run, so no frame shapes. A real keystroke makes a text the
//! engine has not seen and shapes it (about 0.2 ms per kB of Latin text,
//! design 2.1 §9.2), which allocates and would bury the history's budget;
//! that cost is not in this row.
//!
//! [`FieldTypeLoad::of`] types [`WARM_CYCLES`] runs and their deletes (of
//! one keystroke each for `field_group_2k`) before the row counts, twice
//! the groups an undo history keeps, so a history is at its bound,
//! dropping its oldest group in place, with its storage at its high-water
//! mark (design 2.1 §5.1): the row's frames allocate nothing.
//!
//! The keystrokes go in as key events carrying their text, a plain field's
//! path today. When plain fields take their text from the host's text
//! system (design 2.1, T6b), typing comes as a text event instead, and this
//! row must send that.
//!
//! Each frame asserts what it did, the positive control its row rests on:
//! the text and the caret it left, its visits and its writes. A frame that
//! did less stops the run instead of reading as faster.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::input::{
    Command, Input, Key, Modifiers, NamedKey, Pending, Stamp, Text as InputText,
};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId, TextConfig};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::edit::{
    Edit, EditBuffer, HistoryLimits, PlainLine, Recording, TextHistory, UndoKind,
};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_types::{EditDirection, EditUnit};

use super::{FieldState, TextField};
use crate::{Component, Ui};

/// The window: 480 x 120 pixels at 2x.
const VIEW: (u32, u32, f32) = (480, 120, 2.0);
/// The field's width.
const WIDTH: f32 = 400.0;
/// The text's length in bytes.
const BYTES: usize = 2_048;
/// The words the text repeats.
const WORDS: &str = "the quick brown fox jumps over the lazy dog ";
/// The time between frames.
const FRAME: Duration = Duration::from_micros(6_061);
/// The most frames the mount may take to come to rest.
const SETTLE: usize = 64;
/// The keystrokes of a run: this many "x"s, then this many Backspaces.
const RUN: usize = 16;
/// The runs, each typed and then deleted (two undo groups), that
/// [`FieldTypeLoad::of`] types before the row counts: 512 groups, twice
/// the 256 an undo history keeps.
const WARM_CYCLES: usize = 256;
/// The Undo and Redo pairs [`FieldStep::Undo`]'s load runs before the row
/// counts.
const WARM_UNDOS: usize = 32;
/// A keystroke frame's visits: Build, Measure, Place, Paint and Props.
/// The field paints its text again and writes its props (the scroll);
/// nothing builds, measures or places.
const FRAME_LANES: [u64; 5] = [0, 0, 0, 1, 1];

kui_core::state! {
    /// [`FieldTypeLoad`]'s page.
    struct FieldPage {
        field: FieldState,
    }
}

/// One plain single-line field.
#[derive(PartialEq)]
struct FieldScreen {
    st: StateId<FieldPage>,
    style: StyleId,
}

impl Component for FieldScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(TextField::of(FieldPage::field(self.st), self.style).width(WIDTH));
    }
}

/// A frame's visits: Build, Measure, Place, Paint and Props.
fn lanes(v: Visits) -> [u64; 5] {
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

/// The text [`FieldTypeLoad`] starts from: [`WORDS`] again and again, cut
/// at [`BYTES`].
fn words() -> String {
    let mut text = WORDS.repeat(BYTES / WORDS.len() + 1);
    text.truncate(BYTES);
    text
}

/// What each frame of a [`FieldTypeLoad`] does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldStep {
    /// `widgets/field_type_2k`: runs of 16 "x"s typed, then deleted.
    Type,
    /// `widgets/field_group_2k`: "x" and a Backspace in turn, each a group
    /// of its own.
    Group,
    /// `widgets/field_undo_2k`: Undo and Redo in turn, of a run of 16
    /// Backspaces.
    Undo,
}

/// A focused field of 2,048 bytes and its frame.
pub struct FieldTypeLoad {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    now: Instant,
    st: StateId<FieldPage>,
    /// What each frame does.
    step: FieldStep,
    /// The keystrokes of a run: [`RUN`], or 1 for [`FieldStep::Group`].
    run: usize,
    /// The "x"s past [`BYTES`], 0 to `run`.
    typed: usize,
    /// The run is being deleted (else it is typed).
    deleting: bool,
}

impl FieldTypeLoad {
    /// [`Self::of`] for `widgets/field_type_2k`.
    ///
    /// # Panics
    ///
    /// As [`Self::of`].
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>) -> Self {
        Self::of(FieldStep::Type, fonts)
    }

    /// The field, its text shaped from `fonts`, focused with its caret at
    /// the end, come to rest, and warmed: 256 runs typed and
    /// deleted, then for [`FieldStep::Undo`] 32 Undos and
    /// Redos.
    ///
    /// # Panics
    ///
    /// When the mount does not come to rest, the field is not the window's
    /// one focusable node, or a warm-up step does other work than its own.
    #[must_use]
    pub fn of(step: FieldStep, fonts: Arc<FontLibrary>) -> Self {
        let mut styles = DeclaredStyles::new();
        let line = TextStyle::default().font_size(13.0).max_lines(1);
        let style = styles.declare(&line.overflow(TextOverflow::Visible));
        let config = Config {
            nodes: 64,
            rows: 32,
            ..Config::default()
        }
        .with_text(TextConfig::new(fonts, styles));
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(VIEW.0, VIEW.1, VIEW.2);
        let text = words();
        let (themes, st) = {
            let mut lease = unrooted.lease();
            let themes = crate::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| FieldPage {
                field: FieldState::with_capacity(cx, 2 * BYTES),
            });
            lease.update(st, |page, marks| {
                let _ = page.field.set_text(marks, &text);
            });
            (themes, st)
        };
        let screen = FieldScreen { st, style };
        let mut load = Self {
            phases: unrooted.root(themes.root(screen)),
            delta: FrameDelta::with_capacity(DeltaCapacity::STARTING),
            pending: Pending::new(),
            now: Instant::now(),
            st,
            step,
            run: if step == FieldStep::Group { 1 } else { RUN },
            typed: 0,
            deleting: false,
        };
        load.settle();
        let field = load.field();
        load.phases.lease().focus(Some(field));
        load.settle();
        assert_eq!(
            load.phases.focused(),
            Some(field),
            "the field has the focus"
        );
        load.end();
        load.settle();
        load.check();
        for _ in 0..WARM_CYCLES * 2 * load.run {
            let _ = load.keystroke();
        }
        assert_eq!(load.typed, 0, "whole runs");
        if step == FieldStep::Undo {
            for _ in 0..2 * WARM_UNDOS {
                let _ = load.frame();
            }
        }
        load
    }

    /// The window's one focusable node: the field.
    fn field(&self) -> NodeId {
        let nodes = self.phases.nodes();
        let mut stack = vec![self.phases.root()];
        let mut found = Vec::new();
        while let Some(node) = stack.pop() {
            let mounted = nodes.node(node).expect("mounted");
            if mounted.flags().contains(NodeFlags::FOCUSABLE) {
                found.push(node);
            }
            stack.extend(nodes.children(node).expect("mounted").iter());
        }
        assert_eq!(found.len(), 1, "one focusable node, the field");
        found[0]
    }

    /// The field's text.
    #[cfg(test)]
    fn text(&mut self) -> String {
        let lease = self.phases.lease();
        let page = lease.state(self.st).expect("the page");
        page.field.text(&lease).to_owned()
    }

    /// Assert the text is [`words`] then the run's "x"s, with the caret at
    /// its end. It reads the length, the words' last two bytes, the "x"s and
    /// the caret, so a check allocates nothing and costs the frame little;
    /// the tests compare the whole text.
    fn check(&mut self) {
        let len = BYTES + self.typed;
        let lease = self.phases.lease();
        let page = lease.state(self.st).expect("the page");
        let value = page.field.get(&lease);
        let text = value.text().as_bytes();
        let selection = value.selection();
        assert!(
            text.len() == len
                && text.get(BYTES - 2..BYTES) == Some(b"mp".as_slice())
                && text[BYTES..].iter().all(|&b| b == b'x')
                && (selection.anchor, selection.head) == (len, len),
            "the words then {} \"x\", the caret at the end: {} bytes, {selection:?}",
            self.typed,
            text.len()
        );
    }

    /// One frame and its re-test; its visits.
    fn run(&mut self) -> Visits {
        self.now += FRAME;
        self.delta.reset();
        let before = self.phases.visits();
        let _ = self.phases.frame_sampled(false, self.now, &mut self.delta);
        let visits = self.phases.visits().since(before);
        self.phases.rehover(self.now);
        visits
    }

    /// Frames until one does nothing.
    fn settle(&mut self) {
        for _ in 0..SETTLE {
            self.phases.dispatch(&mut self.pending, self.now);
            let v = self.run();
            if lanes(v) == [0; 5]
                && self.delta.rows().is_empty()
                && self.delta.segments().is_empty()
            {
                return;
            }
        }
        panic!("the field did not come to rest in {SETTLE} frames");
    }

    /// A key down and up: `key`, typing `text` on the down.
    fn press(&mut self, key: Key, text: &str) {
        let stamp = Stamp::at(self.now);
        let typed = if text.is_empty() {
            InputText::EMPTY
        } else {
            self.pending.text(text)
        };
        for (pressed, text) in [(true, typed), (false, InputText::EMPTY)] {
            self.pending.push(Input::Key {
                key,
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text,
                command: None,
                stamp,
            });
        }
    }

    /// The caret to the end of the text: End.
    fn end(&mut self) {
        let stamp = Stamp::at(self.now);
        for pressed in [true, false] {
            self.pending.push(Input::Key {
                key: Key::Named(NamedKey::End),
                code: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
                text: InputText::EMPTY,
                command: None,
                stamp,
            });
        }
    }

    /// One timed frame: the step, then the frame; checked.
    ///
    /// # Panics
    ///
    /// When the frame did other work than the step's.
    pub fn frame(&mut self) -> Visits {
        if self.step == FieldStep::Undo {
            self.undo_or_redo()
        } else {
            self.keystroke()
        }
    }

    /// One frame: the Edit menu's Undo of the run's Backspaces, or their
    /// Redo, in turn; checked.
    fn undo_or_redo(&mut self) -> Visits {
        let command = if self.typed == 0 {
            Command::Undo
        } else {
            Command::Redo
        };
        self.typed = self.run - self.typed;
        self.pending.push(Input::Command {
            command,
            text: InputText::EMPTY,
            seen: 0,
            repeat: false,
            stamp: Stamp::at(self.now),
        });
        self.settled()
    }

    /// One frame: a keystroke, the run's next "x" or Backspace; checked.
    fn keystroke(&mut self) -> Visits {
        if self.deleting {
            self.press(Key::Named(NamedKey::Backspace), "");
            self.typed -= 1;
            self.deleting = self.typed > 0;
        } else {
            self.press(Key::Character('x'), "x");
            self.typed += 1;
            self.deleting = self.typed == self.run;
        }
        self.settled()
    }

    /// The queued step dispatched, then the frame; checked.
    fn settled(&mut self) -> Visits {
        self.phases.dispatch(&mut self.pending, self.now);
        let v = self.run();
        self.check();
        assert_eq!(
            lanes(v),
            FRAME_LANES,
            "a step: the field's text and scroll, and nothing else"
        );
        assert_eq!(
            (self.delta.segments().len(), self.delta.rows().len()),
            (1, 1),
            "a step writes the field's segment and its scroll row, and nothing else"
        );
        assert!(!self.phases.take_beep(), "the field answered the step");
        v
    }
}

/// `widgets/field_history_2k`'s frames: a text field's undo history alone.
///
/// It works on [`FieldTypeLoad`]'s 2,048 bytes of words, its caret at the
/// end, with no window, layout or paint, so the history's own cost has a
/// row near its size (design 2.1 §5.2: at most 0.5 µs a keystroke for the
/// history). Each frame is four steps: "x" typed and a Backspace, each a
/// group of its own that takes the next stamp and drops the history's
/// oldest (the history is at its bound of 256, warmed with 512 groups),
/// then Undo of the Backspace and its Redo. Every step is checked, and the text is the words again after
/// each frame. Not API.
#[derive(Debug)]
pub struct HistoryStepLoad {
    buffer: EditBuffer,
    history: TextHistory,
    /// The newest stamp taken, as a window's.
    stamp: u64,
}

impl Default for HistoryStepLoad {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryStepLoad {
    /// The words in a single-line buffer, its history warmed to its bound.
    #[must_use]
    pub fn new() -> Self {
        let mut history = TextHistory::new(HistoryLimits::DEFAULT);
        history.reserve_first();
        let mut load = Self {
            buffer: EditBuffer::with_text(&words(), true),
            history,
            stamp: 0,
        };
        for _ in 0..WARM_CYCLES {
            load.frame();
        }
        load
    }

    /// One frame's four steps. The text's length after it, 2,048.
    ///
    /// # Panics
    ///
    /// When a step did not do what it is for: a run that times less than
    /// the row says stops instead.
    pub fn frame(&mut self) -> usize {
        let typed = Edit::Insert {
            text: "x",
            replace: None,
        };
        self.record(typed, UndoKind::Typing);
        let backspace = Edit::Delete {
            dir: EditDirection::Backward,
            unit: EditUnit::Grapheme,
        };
        self.record(backspace, UndoKind::Delete);
        let undone = self.history.undo(&mut self.buffer);
        assert!(
            undone.is_some_and(|applied| applied.text),
            "Undo put the x back"
        );
        assert_eq!(self.buffer.text().len(), BYTES + 1, "the x back");
        let redone = self.history.redo(&mut self.buffer);
        assert!(redone.is_some_and(|applied| applied.text), "Redo took it");
        let len = self.buffer.text().len();
        assert_eq!(len, BYTES, "the words again");
        len
    }

    /// The user's edit `edit` of `kind`, recorded as a window's field
    /// records it: with the newest stamp read before it, and a group it
    /// opens taking the next one.
    fn record(&mut self, edit: Edit<'_>, kind: UndoKind) {
        let into = Recording {
            history: &mut self.history,
            kind,
            newest: self.stamp,
        };
        let applied = self.buffer.apply_recorded(edit, &PlainLine, into);
        assert!(applied.text, "{kind:?} changed the text");
        assert!(self.history.wants_stamp(), "{kind:?} opened a group");
        self.stamp += 1;
        self.history.set_stamp(self.stamp);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kui_core::input::{Key, NamedKey};
    use kui_core::phase::PAINT;

    use super::{
        BYTES, FieldStep, FieldTypeLoad, HistoryStepLoad, RUN, WARM_CYCLES, WARM_UNDOS, words,
    };

    /// A history step leaves the words, and the history at its bound,
    /// both groups of a frame its newest (the Backspace's to undo, after
    /// its Redo).
    #[test]
    fn history_steps_leave_the_words() {
        let mut load = HistoryStepLoad::new();
        assert_eq!(load.buffer.text(), words(), "warmed by whole frames");
        for _ in 0..8 {
            assert_eq!(load.frame(), BYTES);
            assert_eq!(load.buffer.text(), words());
            let tops = load.history.tops();
            assert_eq!(tops.undo.and_then(|top| top.stamp), Some(load.stamp));
            assert!(tops.redo.is_none(), "redone");
        }
    }

    /// The words end "mp" ([`FieldTypeLoad::check`] reads it), and are
    /// 2 KiB.
    #[test]
    fn the_words_are_2_kib() {
        let words = words();
        assert_eq!(words.len(), BYTES);
        assert!(words.ends_with("mp"), "{words}");
    }

    /// The keystrokes type a run of "x"s and then delete it, again and
    /// again, the whole text checked after each.
    #[test]
    fn keystrokes_type_a_run_then_delete_it() {
        let mut load = FieldTypeLoad::new(Arc::new(kui_text::testing::plex_sans()));
        assert_eq!(load.text(), words(), "warmed by whole runs");
        let warm = u64::try_from(WARM_CYCLES * 2 * RUN).expect("a count");
        assert!(
            load.phases.visits().lane(PAINT) >= warm,
            "warmed: a Paint for each warm-up keystroke"
        );
        for _ in 0..2 {
            for typed in (1..=RUN).chain((0..RUN).rev()) {
                let _ = load.frame();
                assert_eq!(load.text(), words() + &"x".repeat(typed));
            }
        }
    }

    /// A group step types "x" and deletes it in turn, warmed by 512 of
    /// them.
    #[test]
    fn group_steps_type_and_delete_in_turn() {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut load = FieldTypeLoad::of(FieldStep::Group, fonts);
        assert_eq!(load.text(), words());
        let warm = u64::try_from(WARM_CYCLES * 2).expect("a count");
        assert!(load.phases.visits().lane(PAINT) >= warm, "warmed");
        for _ in 0..4 {
            let _ = load.frame();
            assert_eq!(load.text(), words() + "x");
            let _ = load.frame();
            assert_eq!(load.text(), words());
        }
    }

    /// An undo step puts back the run's "x"s, and the next takes them away
    /// again: Undo and Redo of the run of Backspaces, the field answering,
    /// past the history's 256-group depth so Undo-only would run dry.
    #[test]
    fn undo_steps_put_back_the_run_and_take_it_away() {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut load = FieldTypeLoad::of(FieldStep::Undo, fonts);
        assert_eq!(load.text(), words(), "warmed by whole pairs");
        let warm = u64::try_from(WARM_CYCLES * 2 * RUN + 2 * WARM_UNDOS).expect("a count");
        assert!(load.phases.visits().lane(PAINT) >= warm, "warmed");
        for _ in 0..WARM_CYCLES {
            let _ = load.frame();
            assert_eq!(load.text(), words() + &"x".repeat(RUN), "undone");
            let _ = load.frame();
            assert_eq!(load.text(), words(), "redone");
        }
    }

    /// The check reads the caret: one a character back from the end, the
    /// text unchanged, stops the run.
    #[test]
    #[should_panic(expected = "the caret at the end")]
    fn a_caret_away_from_the_end_stops_the_run() {
        let mut load = FieldTypeLoad::new(Arc::new(kui_text::testing::plex_sans()));
        load.press(Key::Named(NamedKey::ArrowLeft), "");
        load.phases.dispatch(&mut load.pending, load.now);
        let _ = load.run();
        load.check();
    }
}
