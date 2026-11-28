//! loom model of the text client's protocol between the main thread and
//! the UI thread: the main thread numbers its text inputs, holds them in
//! its overlay ([`ImeOverlay`]) and sends them down a bounded channel, with
//! an outbox behind it when the channel is full (a model of kui-app's
//! runner: a text input or a key the full channel refuses waits, and every
//! event after it queues behind it; the runner drops only pointer moves,
//! which the model does not send, and the outbox's cap is not modelled);
//! the UI thread applies each by the fate rule and stores a snapshot after
//! each step in the slot (`src/app/ime_slot.rs`, included by path against
//! loom's atomics). The UI side here is a model of kui-core's: it applies
//! the same rules with the same shared code ([`TextEntry::ended_by`],
//! [`ImePrediction::apply`], [`kui_types::ImeReplace::honoured`]), on
//! fields that are a prediction each.
//!
//! Each scenario runs under every interleaving up to loom's preemption
//! bound, then both sides finish, and the run is checked:
//! - every input reaches the UI thread, in the order it was numbered, so
//!   none is dropped and none overtakes another (the outbox included);
//! - every Tab reaches it, in its place among the inputs;
//! - no fresh input is dropped as dead;
//! - no continuation lands in another field than its composition's start;
//! - each input the main thread folded away (its composition ended by a
//!   snapshot's barrier) is one the UI thread drops as dead, and the
//!   overlay holds exactly the inputs no snapshot includes or folded;
//! - each snapshot's barrier and `seq` never go back;
//! - the main thread keeps no marked text for a composition the UI thread
//!   ended, at rest it holds marked text exactly while the focused field
//!   does, and, when nothing but its own inputs changed the field since
//!   its last snapshot, its answers are the field's;
//! - the mode the main thread routes by is, at every take, the one of the
//!   field the taken snapshot answers for (`Text`, `Password` for a field
//!   that hides its text, `Disabled` with no text focus), and a password's
//!   snapshot carries bullets only and answers no substring: the mode
//!   rides in its snapshot, never ahead of it nor behind it.
//!
//! The main side takes each snapshot as the text view's `take_snapshot`
//! and `apply_mode` do: a mode change from one that takes text drops the
//! marked text, and, when the text system stays on and the snapshot's
//! barrier did not end the composition, tells the field with an empty
//! mark that continues it (a field turning secure mid-composition, or a
//! focus moving between a text and a password field); with the mode
//! unchanged, a composition the barrier ended is dropped. With the mode
//! `Disabled` it keeps no composition, as the view's send does; a text
//! step then stands for the key the view sends in its place (the UI
//! side's `Fate::Key`), so it is still numbered and sent.
//!
//! The crate compiles only under `cfg(loom)`, as `loom_ime_slot.rs` does.
//! From the workspace root:
//!
//! ```text
//! CARGO_TARGET_DIR=target/loom RUSTFLAGS="--cfg loom" LOOM_MAX_PREEMPTIONS=3 \
//!   cargo test --locked --release -p kui-host --test loom_ime_protocol
//! ```

#![cfg(loom)]

// The slot's own source, compiled into this crate against loom.
#[allow(dead_code)]
#[path = "../src/app/ime_slot.rs"]
mod ime_slot;

use std::collections::VecDeque;

use ime_slot::{ImeSlot, ImeSlotTx, ime_slot};
use kui_host::app::ime_overlay::ImeOverlay;
use kui_host::input::{ImeReplace, TextInputEvent};
use kui_types::{
    EditDirection, EditUnit, ImeEdit, ImeMode, ImePrediction, ImeSnapshot, ImeSnapshotLocal, Rect,
    TextCommand, TextEntry, Utf16Range,
};
use loom::sync::{Arc, Mutex};
use loom::thread;

/// What the main thread does, in order.
#[derive(Debug, Clone, Copy)]
enum Step {
    /// `setMarkedText:` with this text.
    Mark(&'static str),
    /// `insertText:` with this text.
    Insert(&'static str),
    /// Press-and-hold's accent: `insertText:` replacing the character
    /// before the caret, its range read from the overlay just before.
    Accent(&'static str),
    /// `unmarkText`.
    Unmark,
    /// A command the text system raised with no key.
    Command,
    /// Tab to the field at this index: a key down the same channel, which
    /// waits in the outbox as a text input does.
    Tab(usize),
    /// A turn: take the latest snapshot.
    Sync,
    /// The text system asks for the marked range at once.
    Query,
}

/// What the UI thread does, in order, besides what the channel brings.
#[derive(Debug, Clone, Copy)]
enum Ui {
    /// Dispatch the next message, if any.
    Dispatch,
    /// A program moves the focus to the field at this index.
    Focus(usize),
    /// A program sets the focused field's text.
    SetText,
    /// The focused field starts or stops hiding its text.
    Secure(bool),
}

/// One message down the channel.
#[derive(Debug, Clone)]
enum Msg {
    Text(TextEntry, TextInputEvent),
    Tab(usize),
}

/// What the UI thread did with a text input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fate {
    /// Applied to the field with this owner.
    Applied(u64),
    /// Its composition was over: dropped.
    Dead,
    /// A fresh insert reaching a focus that takes no text: the key it was.
    Key,
    /// Any other input reaching a focus that takes no text.
    Dropped,
    /// A command, applied to the focused field.
    Command,
}

struct Scenario {
    /// Whether each field takes text; the focus starts on the first.
    fields: &'static [bool],
    /// The field, taking text, that hides it (a password), if any.
    password: Option<usize>,
    /// The channel's capacity.
    capacity: usize,
    main: &'static [Step],
    ui: &'static [Ui],
    /// Each field's final length, when the scenario fixes it.
    lengths: Option<&'static [u32]>,
}

type Ring = Arc<Mutex<VecDeque<Msg>>>;

fn units(text: &str) -> u32 {
    u32::try_from(text.encode_utf16().count()).expect("short")
}

/// The main thread: the text view's numbering and marked length, its
/// overlay, its mode, and the outbox.
struct Main {
    overlay: ImeOverlay,
    /// The mode it routes by: the last snapshot's.
    mode: ImeMode,
    /// The mode each owner's field takes, by owner (the field's index
    /// plus one); `None` for a field taking text that may hide it.
    modes: Vec<Option<ImeMode>>,
    slot: ImeSlot,
    ring: Ring,
    capacity: usize,
    outbox: VecDeque<Msg>,
    /// The marked text's length, as the text system last set it.
    marked: u32,
    /// The last number given, and the current composition's first.
    last: u64,
    comp_start: u64,
    /// The inputs the overlay should hold: sent, not commands, neither
    /// included in a snapshot nor folded.
    inflight: VecDeque<TextEntry>,
    /// The inputs a snapshot's barrier folded away.
    folded: Vec<u64>,
    /// Each Tab: the last input numbered before it.
    tabs: Vec<u64>,
}

impl Main {
    fn new(slot: ImeSlot, ring: Ring, capacity: usize, scenario: &Scenario) -> Self {
        let toggles = scenario.ui.iter().any(|ui| matches!(ui, Ui::Secure(_)));
        let modes = (0..scenario.fields.len())
            .map(|i| {
                if !scenario.fields[i] {
                    Some(ImeMode::Disabled)
                } else if toggles {
                    None
                } else if scenario.password == Some(i) {
                    Some(ImeMode::Password)
                } else {
                    Some(ImeMode::Text)
                }
            })
            .collect();
        Self {
            overlay: ImeOverlay::new(),
            mode: ImeMode::Disabled,
            modes,
            slot,
            ring,
            capacity,
            outbox: VecDeque::new(),
            marked: 0,
            last: 0,
            comp_start: 0,
            inflight: VecDeque::new(),
            folded: Vec::new(),
            tabs: Vec::new(),
        }
    }

    /// The text view's sync: take the latest snapshot and apply its mode
    /// (module doc), or with the mode unchanged discard the marked text
    /// its barrier ended; then the turn's flush of the outbox.
    fn sync(&mut self) {
        if let Some(snapshot) = self.slot.take() {
            let last = *self.overlay.snapshot();
            assert!(
                snapshot.seq >= last.seq && snapshot.barrier >= last.barrier,
                "a snapshot went back: {snapshot:?} after {last:?}"
            );
            while self
                .inflight
                .front()
                .is_some_and(|entry| entry.seq <= snapshot.seq)
            {
                self.inflight.pop_front();
            }
            let folded = &mut self.folded;
            self.inflight.retain(|entry| {
                let ended = entry.ended_by(snapshot.barrier);
                if ended {
                    folded.push(entry.seq);
                }
                !ended
            });
            let took = self.overlay.take(snapshot);
            assert_eq!(
                self.overlay.held(),
                self.inflight.len(),
                "the overlay's fold"
            );
            // The view applies the snapshot's mode as it takes it.
            let was = std::mem::replace(&mut self.mode, snapshot.mode());
            if was == self.mode {
                if took.discard {
                    self.marked = 0;
                }
            } else if was != ImeMode::Disabled {
                let marked = std::mem::take(&mut self.marked) > 0;
                self.overlay.discarded();
                if marked && self.mode != ImeMode::Disabled && !took.discard {
                    // `cancelled()`: an empty mark ends the field's
                    // composition.
                    let input = TextInputEvent::Mark {
                        text: "".into(),
                        selected: Utf16Range::new(0, 0),
                        replace: None,
                    };
                    self.number(input, true);
                }
            }
            self.check_mode(&snapshot);
        }
        self.flush();
    }

    /// The mode is the one of the field the snapshot answers for (on, for
    /// a field that may hide its text), and a password's text left the UI
    /// thread as bullets only, and answers no substring.
    fn check_mode(&mut self, snapshot: &ImeSnapshot) {
        let owner = usize::try_from(snapshot.owner).expect("small");
        let wanted = owner
            .checked_sub(1)
            .map_or(Some(ImeMode::Disabled), |field| self.modes[field]);
        match wanted {
            Some(wanted) => assert_eq!(self.mode, wanted, "the mode of {snapshot:?}"),
            None => assert_ne!(self.mode, ImeMode::Disabled, "the mode of {snapshot:?}"),
        }
        if self.mode == ImeMode::Password {
            assert!(
                self.overlay.substring(Utf16Range::new(0, 1)).is_none(),
                "a password's substring: {snapshot:?}"
            );
        }
        if let Some(text) = &snapshot.text {
            let bullet = |unit: &u16| *unit == ImeSnapshotLocal::BULLET;
            if self.mode == ImeMode::Password {
                assert!(text.window().iter().all(bullet), "shown: {snapshot:?}");
            } else {
                assert!(!text.window().iter().any(bullet), "hidden: {snapshot:?}");
            }
        }
    }

    /// Send what waits, oldest first, until the channel is full.
    fn flush(&mut self) {
        while let Some(msg) = self.outbox.pop_front() {
            let mut ring = self.ring.lock().unwrap();
            if ring.len() == self.capacity {
                drop(ring);
                self.outbox.push_front(msg);
                return;
            }
            ring.push_back(msg);
        }
    }

    /// The runner's send: behind anything waiting, else down the channel;
    /// when the channel is full, the message waits.
    fn post(&mut self, msg: Msg) {
        if self.outbox.is_empty() {
            let mut ring = self.ring.lock().unwrap();
            if ring.len() < self.capacity {
                ring.push_back(msg);
                return;
            }
        }
        self.outbox.push_back(msg);
    }

    /// Send `input` as the text system raised it: it continues the
    /// composition while text is marked.
    fn send(&mut self, input: TextInputEvent) {
        let continues = self.marked > 0;
        self.number(input, continues);
    }

    /// Number `input` as the view and the runner do (`continues`: the
    /// view's `TextFrom`), hold it, and send it behind anything waiting.
    /// With the mode `Disabled` no composition goes on (module doc).
    fn number(&mut self, input: TextInputEvent, continues: bool) {
        let entry = if matches!(input, TextInputEvent::Command(_)) {
            self.last += 1;
            TextEntry::fresh(self.last)
        } else {
            let now = match &input {
                TextInputEvent::Mark { text, .. } if self.mode != ImeMode::Disabled => units(text),
                _ => 0,
            };
            self.marked = now;
            self.last += 1;
            if !(continues && self.comp_start != 0) {
                self.comp_start = self.last;
            }
            let entry = TextEntry::continues(self.last, self.comp_start);
            self.inflight.push_back(entry);
            entry
        };
        self.overlay.sent(entry, &input);
        if self.mode == ImeMode::Disabled {
            self.overlay.discarded();
        }
        self.post(Msg::Text(entry, input));
    }

    fn step(&mut self, step: Step) {
        // A key-down, and each turn, take the latest snapshot first.
        self.sync();
        match step {
            Step::Mark(text) => self.send(TextInputEvent::Mark {
                text: text.into(),
                selected: Utf16Range::empty(units(text)),
                replace: None,
            }),
            Step::Insert(text) => self.send(TextInputEvent::Insert {
                text: text.into(),
                replace: None,
            }),
            Step::Accent(text) => {
                let replace = self.overlay.selected_range().map(|at| ImeReplace {
                    range: Utf16Range::new(at.start.saturating_sub(1), at.start),
                    foreign: self.overlay.answered(),
                });
                self.send(TextInputEvent::Insert {
                    text: text.into(),
                    replace,
                });
            }
            Step::Unmark => self.send(TextInputEvent::Unmark),
            Step::Command => self.send(TextInputEvent::Command(TextCommand::Move {
                dir: EditDirection::Backward,
                unit: EditUnit::Document,
                extend: false,
            })),
            Step::Tab(to) => {
                self.post(Msg::Tab(to));
                self.tabs.push(self.last);
            }
            Step::Sync => {}
            Step::Query => {
                // While every field takes text, the answer follows the
                // text system's own marks at once.
                assert_eq!(
                    self.overlay.marked_range().map(Utf16Range::len),
                    (self.marked > 0).then_some(self.marked),
                    "the marked range"
                );
            }
        }
    }
}

struct Field {
    owner: u64,
    text: bool,
    /// It hides its text: a password.
    secure: bool,
    state: ImePrediction,
}

/// The UI thread: a model of kui-core's fate rule over the fields.
struct Core {
    tx: ImeSlotTx,
    ring: Ring,
    fields: Vec<Field>,
    focus: usize,
    seq: u64,
    barrier: u64,
    foreign: u32,
    fates: Vec<(TextEntry, Fate)>,
    /// Each Tab dispatched: the last input dispatched before it.
    tabs: Vec<u64>,
}

impl Core {
    fn new(tx: ImeSlotTx, ring: Ring, fields: &[bool], password: Option<usize>) -> Self {
        let fields = (1_u64..)
            .zip(fields)
            .enumerate()
            .map(|(i, (owner, &text))| Field {
                owner,
                text,
                secure: password == Some(i),
                state: ImePrediction {
                    len: 0,
                    selected: Utf16Range::empty(0),
                    marked: None,
                    revision: 0,
                },
            })
            .collect();
        Self {
            tx,
            ring,
            fields,
            focus: 0,
            seq: 0,
            barrier: 0,
            foreign: 0,
            fates: Vec::new(),
            tabs: Vec::new(),
        }
    }

    fn snapshot(&self) -> ImeSnapshot {
        let field = &self.fields[self.focus];
        let text = field.text.then(|| {
            let mut local = ImeSnapshotLocal::empty(Rect::ZERO);
            local.utf16_len = field.state.len;
            local.selected = field.state.selected;
            local.marked = field.state.marked;
            local.revision = field.state.revision;
            // Its text, as one letter per unit, from the start.
            let shown = usize::try_from(field.state.len)
                .expect("small")
                .min(ImeSnapshotLocal::WINDOW);
            local.window_len = u8::try_from(shown).expect("short");
            local.window[..shown].fill(u16::from(b'x'));
            local.secure = field.secure;
            // kui-core's text query hides a password's answer.
            local.hide()
        });
        ImeSnapshot {
            text,
            owner: if field.text { field.owner } else { 0 },
            seq: self.seq,
            barrier: self.barrier,
            foreign: self.foreign,
            geometry_ok: true,
        }
    }

    fn publish(&mut self) {
        let snapshot = self.snapshot();
        self.tx.store(snapshot);
    }

    /// The focused field starts or stops hiding its text; its composition
    /// goes on until the main thread's empty mark ends it.
    fn secure(&mut self, on: bool) {
        self.fields[self.focus].secure = on;
        self.publish();
    }

    /// A focus change: the old field's marked text is kept (the UI side's
    /// unmark), and every composition started so far is over.
    fn focus(&mut self, to: usize) {
        let old = &mut self.fields[self.focus].state;
        if old.marked.is_some() {
            old.apply(ImeEdit::Unmark);
        }
        self.barrier = self.seq;
        self.foreign = self.foreign.wrapping_add(1);
        self.focus = to;
        self.publish();
    }

    /// A program's edit replaces the text; it ends a composition in it.
    fn set_text(&mut self) {
        let field = &mut self.fields[self.focus];
        if field.state.marked.is_some() {
            self.barrier = self.seq;
        }
        field.state = ImePrediction {
            len: 3,
            selected: Utf16Range::empty(3),
            marked: None,
            revision: field.state.revision.wrapping_add(1),
        };
        self.foreign = self.foreign.wrapping_add(1);
        self.publish();
    }

    /// Dispatch the next message; false with none.
    fn dispatch(&mut self) -> bool {
        let Some(msg) = self.ring.lock().unwrap().pop_front() else {
            return false;
        };
        match msg {
            Msg::Tab(to) => {
                self.tabs.push(self.seq);
                self.focus(to);
            }
            Msg::Text(entry, input) => {
                self.seq = entry.seq;
                let fate = self.fate(entry, &input);
                self.fates.push((entry, fate));
                self.publish();
            }
        }
        true
    }

    fn fate(&mut self, entry: TextEntry, input: &TextInputEvent) -> Fate {
        let foreign = self.foreign;
        let field = &mut self.fields[self.focus];
        let honoured = |replace: &Option<ImeReplace>| replace.and_then(|r| r.honoured(foreign));
        match input {
            TextInputEvent::Command(_) => {
                if field.text {
                    field.state.selected = Utf16Range::empty(0);
                    self.foreign = foreign.wrapping_add(1);
                }
                Fate::Command
            }
            _ if entry.ended_by(self.barrier) => Fate::Dead,
            TextInputEvent::Insert { .. } if !field.text && entry.comp_start == entry.seq => {
                Fate::Key
            }
            _ if !field.text => Fate::Dropped,
            TextInputEvent::Insert { text, replace } => {
                field.state.apply(ImeEdit::Insert {
                    units: units(text),
                    replace: honoured(replace),
                });
                Fate::Applied(field.owner)
            }
            TextInputEvent::Mark {
                text,
                selected,
                replace,
            } => {
                field.state.apply(ImeEdit::Mark {
                    units: units(text),
                    selected: *selected,
                    replace: honoured(replace),
                });
                Fate::Applied(field.owner)
            }
            TextInputEvent::Unmark => {
                field.state.apply(ImeEdit::Unmark);
                Fate::Applied(field.owner)
            }
            _ => unreachable!("no other text input is modelled"),
        }
    }
}

fn run(scenario: &'static Scenario) {
    loom::model(move || {
        let (slot, tx) = ime_slot(ImeSnapshot::NONE);
        let ring: Ring = Arc::new(Mutex::new(VecDeque::new()));
        let mut core = Core::new(tx, Arc::clone(&ring), scenario.fields, scenario.password);
        core.publish();
        let mut main = Main::new(slot, ring, scenario.capacity, scenario);
        let ui = thread::spawn(move || {
            for &step in scenario.ui {
                match step {
                    Ui::Dispatch => {
                        core.dispatch();
                    }
                    Ui::Focus(to) => core.focus(to),
                    Ui::SetText => core.set_text(),
                    Ui::Secure(on) => core.secure(on),
                }
            }
            core
        });
        for &step in scenario.main {
            main.step(step);
        }
        let mut core = ui.join().unwrap();
        // Both sides finish: the main thread takes the last snapshot (whose
        // mode may send an empty mark), and the outbox drains as the UI
        // thread does.
        main.sync();
        loop {
            main.flush();
            if !core.dispatch() && main.outbox.is_empty() {
                break;
            }
        }
        // With nothing but its own inputs since its last snapshot, the
        // main thread's answers are the field's.
        let last = *main.overlay.snapshot();
        let done = core.snapshot();
        if (last.owner, last.barrier, last.foreign) == (done.owner, done.barrier, done.foreign) {
            assert_eq!(
                main.overlay.prediction(),
                done.text.as_ref().map(ImePrediction::of),
                "the main thread's answers"
            );
        }
        main.sync();
        check(scenario, &main, &core);
    });
}

fn check(scenario: &Scenario, main: &Main, core: &Core) {
    let seqs: Vec<u64> = core.fates.iter().map(|(entry, _)| entry.seq).collect();
    assert_eq!(
        seqs,
        (1..=main.last).collect::<Vec<_>>(),
        "in order, none lost"
    );
    assert_eq!(core.tabs, main.tabs, "every Tab, in its place");
    let fate = |seq| {
        core.fates
            .iter()
            .find(|(e, _)| e.seq == seq)
            .map(|&(_, f)| f)
    };
    for &(entry, got) in &core.fates {
        if entry.comp_start == entry.seq {
            assert_ne!(got, Fate::Dead, "a fresh input was dropped: {entry:?}");
        } else if let Fate::Applied(owner) = got {
            assert_eq!(
                fate(entry.comp_start),
                Some(Fate::Applied(owner)),
                "a continuation landed in another field: {entry:?}"
            );
        }
    }
    for &seq in &main.folded {
        assert_eq!(fate(seq), Some(Fate::Dead), "the main thread folded {seq}");
    }
    assert_eq!(main.overlay.held(), 0, "all drained");
    if main.marked > 0 {
        assert!(
            main.comp_start > core.barrier,
            "marked text kept past its end"
        );
    }
    assert_eq!(
        main.marked > 0,
        core.fields[core.focus].state.marked.is_some(),
        "at rest, text is marked on both sides or neither"
    );
    if let Some(lengths) = scenario.lengths {
        let got: Vec<u32> = core.fields.iter().map(|field| field.state.len).collect();
        assert_eq!(got, lengths, "the fields' lengths");
    }
}

/// `setMarkedText:` followed at once by a query: the answer is the mark,
/// whether or not the UI thread has it yet.
#[test]
fn a_mark_answers_at_once() {
    run(&Scenario {
        password: None,
        fields: &[true],
        capacity: 8,
        main: &[
            Step::Mark("ka"),
            Step::Query,
            Step::Insert("か"),
            Step::Query,
        ],
        ui: &[Ui::Dispatch, Ui::Dispatch],
        lengths: Some(&[1]),
    });
}

/// The focus moves while a composition's inputs are in flight on both
/// sides of the move: those after it are dropped, and a fresh insert goes
/// to the new field.
#[test]
fn an_owner_change_with_inputs_in_flight() {
    run(&Scenario {
        password: None,
        fields: &[true, true],
        capacity: 8,
        main: &[
            Step::Mark("a"),
            Step::Mark("ab"),
            Step::Insert("ab"),
            Step::Insert("c"),
        ],
        ui: &[Ui::Dispatch, Ui::Focus(1), Ui::Dispatch],
        lengths: None,
    });
}

/// A, then B, then A: a composition A started is not resumed in A when the
/// focus comes back.
#[test]
fn a_then_b_then_a() {
    run(&Scenario {
        password: None,
        fields: &[true, true],
        capacity: 8,
        main: &[Step::Mark("a"), Step::Mark("ab"), Step::Insert("ab")],
        ui: &[Ui::Dispatch, Ui::Focus(1), Ui::Focus(0), Ui::Dispatch],
        lengths: None,
    });
}

/// Tab, then fresh inserts before the next field's snapshot reaches the
/// main thread: all reach the next field ("500").
#[test]
fn tab_then_fresh_inserts() {
    run(&Scenario {
        password: None,
        fields: &[true, true],
        capacity: 8,
        main: &[
            Step::Insert("1"),
            Step::Tab(1),
            Step::Insert("5"),
            Step::Insert("0"),
            Step::Insert("0"),
        ],
        ui: &[Ui::Dispatch, Ui::Dispatch, Ui::Dispatch],
        lengths: Some(&[1, 3]),
    });
}

/// A fresh composition races the old field's discard: whichever wins, no
/// continuation lands in the other field and no marked text outlives its
/// composition.
#[test]
fn a_fresh_composition_racing_the_discard() {
    run(&Scenario {
        password: None,
        fields: &[true, true],
        capacity: 8,
        main: &[
            Step::Mark("a"),
            Step::Sync,
            Step::Mark("b"),
            Step::Mark("bc"),
        ],
        ui: &[Ui::Dispatch, Ui::Focus(1), Ui::Dispatch],
        lengths: None,
    });
}

/// A program sets the text between two inserts and press-and-hold's
/// accent: the accent's range counts only when it was read against the
/// text the field still has.
#[test]
fn a_program_edit_between_inserts() {
    run(&Scenario {
        password: None,
        fields: &[true],
        capacity: 8,
        main: &[Step::Insert("a"), Step::Accent("á"), Step::Insert("b")],
        ui: &[Ui::Dispatch, Ui::SetText, Ui::Dispatch],
        lengths: None,
    });
}

/// Press-and-hold's accent replaces the letter still in flight.
#[test]
fn an_accent_replaces_the_letter_in_flight() {
    run(&Scenario {
        password: None,
        fields: &[true],
        capacity: 8,
        main: &[Step::Insert("a"), Step::Accent("á"), Step::Accent("à")],
        ui: &[Ui::Dispatch],
        lengths: Some(&[1]),
    });
}

/// A command between two mutations: the field moves under the main
/// thread's prediction, and the next snapshot corrects it.
#[test]
fn a_command_between_two_mutations() {
    run(&Scenario {
        password: None,
        fields: &[true],
        capacity: 8,
        main: &[
            Step::Mark("a"),
            Step::Unmark,
            Step::Command,
            Step::Insert("b"),
        ],
        ui: &[Ui::Dispatch, Ui::Dispatch],
        lengths: Some(&[2]),
    });
}

/// A focus that takes no text still drains the numbers: the main thread
/// holds nothing at the end.
#[test]
fn a_focus_with_no_text_drains_the_numbers() {
    run(&Scenario {
        password: None,
        fields: &[true, false],
        capacity: 8,
        main: &[Step::Insert("a"), Step::Mark("b"), Step::Insert("b")],
        ui: &[Ui::Focus(1), Ui::Dispatch],
        lengths: None,
    });
}

/// A snapshot that includes some of the inputs in flight: the rest stay
/// held, and the answers follow them.
#[test]
fn a_partial_drain() {
    run(&Scenario {
        password: None,
        fields: &[true],
        capacity: 8,
        main: &[
            Step::Mark("a"),
            Step::Mark("ab"),
            Step::Sync,
            Step::Query,
            Step::Mark("abc"),
            Step::Query,
        ],
        ui: &[Ui::Dispatch],
        lengths: Some(&[3]),
    });
}

/// A full channel: the inputs and the Tab wait in the outbox, in order,
/// whether one waits before the Tab or the full channel refuses the Tab
/// itself, so in every interleaving "c" lands in the second field.
#[test]
fn a_full_ring_keeps_the_order() {
    run(&Scenario {
        password: None,
        fields: &[true, true],
        capacity: 1,
        main: &[
            Step::Insert("a"),
            Step::Insert("b"),
            Step::Tab(1),
            Step::Insert("c"),
        ],
        ui: &[Ui::Dispatch, Ui::Dispatch],
        lengths: Some(&[2, 1]),
    });
}

/// A Tab behind a waiting input: with the UI thread not draining, "b"
/// waits, the Tab queues behind it, and "c" after; all arrive in order.
#[test]
fn a_tab_behind_a_waiting_input_waits_too() {
    run(&Scenario {
        password: None,
        fields: &[true, true],
        capacity: 1,
        main: &[
            Step::Insert("a"),
            Step::Insert("b"),
            Step::Tab(1),
            Step::Insert("c"),
        ],
        ui: &[],
        lengths: Some(&[2, 1]),
    });
}

/// The focus goes from a text field to a password field, then to a node
/// that takes no text, while the main thread types and takes snapshots:
/// whichever snapshot each take finds, the mode it routes by is that
/// snapshot's field's, and the password's text never leaves the UI thread
/// (the mode ordered with its snapshot).
#[test]
fn the_mode_rides_with_its_snapshot() {
    run(&Scenario {
        fields: &[true, true, false],
        password: Some(1),
        capacity: 8,
        main: &[Step::Insert("a"), Step::Mark("b"), Step::Sync],
        ui: &[Ui::Focus(1), Ui::Dispatch, Ui::Focus(2)],
        lengths: None,
    });
}

/// The focused field turns secure while a composition is marked: whichever
/// snapshot each take finds, the main thread drops its marked text and
/// tells the field with an empty mark that continues the composition, so
/// at rest neither side holds marked text; a composition that starts after
/// the field turned secure stays marked on both.
#[test]
fn a_field_turning_secure_mid_composition() {
    run(&Scenario {
        fields: &[true],
        password: None,
        capacity: 8,
        main: &[Step::Mark("a"), Step::Sync],
        ui: &[Ui::Dispatch, Ui::Secure(true), Ui::Dispatch],
        lengths: None,
    });
}
