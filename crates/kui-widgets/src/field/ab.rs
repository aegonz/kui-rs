//! The frames of `kui-render-bench ab`'s and perfcheck's
//! `widgets/field_type_2k` (design 2.1 §5.2): what a keystroke in a text
//! field costs, the row an undo history is measured against. Not API.
//!
//! A single-line field holds 2,048 bytes of words, with the focus and its
//! caret at the end. Each frame is one keystroke, down and up: "x" typed,
//! then a Backspace, in turn, so the text is 2,048 or 2,049 bytes and both
//! texts stay shaped. Each frame asserts what it did, the positive control
//! its row rests on: the text and the caret it left, and its visits. A
//! frame that did less stops the run instead of reading as faster.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::input::{Input, Key, Modifiers, NamedKey, Pending, Stamp, Text as InputText};
use kui_core::node::{NodeFlags, NodeId};
use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, StateId, TextConfig};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};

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

/// A focused field of 2,048 bytes and its keystroke frame.
pub struct FieldTypeLoad {
    phases: Phases,
    delta: FrameDelta,
    pending: Pending,
    now: Instant,
    st: StateId<FieldPage>,
    /// The next keystroke types "x" (else it is a Backspace).
    types: bool,
}

impl FieldTypeLoad {
    /// The field, its text shaped from `fonts`, focused with its caret at
    /// the end, and come to rest.
    ///
    /// # Panics
    ///
    /// When the mount does not come to rest, or the field is not the
    /// window's one focusable node.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>) -> Self {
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
            types: true,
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
        load.check(BYTES);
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

    /// Assert the text is `len` bytes long, [`words`] then an "x" past
    /// [`BYTES`], with the caret at its end. It reads the length, the last
    /// two bytes and the caret, so a check allocates nothing and costs the
    /// frame little; the tests compare the whole text.
    fn check(&mut self, len: usize) {
        let lease = self.phases.lease();
        let page = lease.state(self.st).expect("the page");
        let value = page.field.get(&lease);
        let text = value.text().as_bytes();
        let tail = if len > BYTES { b"px" } else { b"mp" };
        let selection = value.selection();
        assert!(
            text.len() == len
                && text.ends_with(tail)
                && (selection.anchor, selection.head) == (len, len),
            "{len} bytes ending {tail:?}, the caret at the end: {} bytes, {selection:?}",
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

    /// One timed frame: a keystroke, "x" or a Backspace in turn, then the
    /// frame; checked.
    ///
    /// # Panics
    ///
    /// When the frame did other work than the keystroke's.
    pub fn frame(&mut self) -> Visits {
        let types = self.types;
        self.types = !types;
        if types {
            self.press(Key::Character('x'), "x");
        } else {
            self.press(Key::Named(NamedKey::Backspace), "");
        }
        self.phases.dispatch(&mut self.pending, self.now);
        let v = self.run();
        self.check(if types { BYTES + 1 } else { BYTES });
        assert_eq!(
            lanes(v),
            FRAME_LANES,
            "a keystroke: the field's text and scroll, and nothing else"
        );
        v
    }
}

/// A keystroke frame's visits: Build, Measure, Place, Paint and Props.
/// The field paints its text again and writes its props (the caret and
/// the scroll); nothing builds, measures or places.
const FRAME_LANES: [u64; 5] = [0, 0, 0, 1, 1];

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kui_core::input::{Key, NamedKey};

    use super::{BYTES, FieldTypeLoad, lanes, words};

    /// The words end "mp" ([`FieldTypeLoad::check`] reads it), and are
    /// 2 KiB.
    #[test]
    fn the_words_are_2_kib() {
        let words = words();
        assert_eq!(words.len(), BYTES);
        assert!(words.ends_with("mp"), "{words}");
    }

    /// Each keystroke types or deletes its byte, the whole text checked,
    /// and visits the same lanes as the last two.
    #[test]
    fn a_keystroke_frame_types_and_deletes_in_turn() {
        let mut load = FieldTypeLoad::new(Arc::new(kui_text::testing::plex_sans()));
        let first = [lanes(load.frame()), lanes(load.frame())];
        assert_eq!(load.text(), words());
        for _ in 0..8 {
            let typed = lanes(load.frame());
            assert_eq!(load.text(), words() + "x");
            let deleted = lanes(load.frame());
            assert_eq!(load.text(), words());
            assert_eq!([typed, deleted], first);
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
        load.check(BYTES);
    }
}
