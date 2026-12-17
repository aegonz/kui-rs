//! The window's locale facts ([`super`]): a change re-runs the nodes that
//! read what moved and no other; one no node reads asks for no frame; an
//! older value changes nothing; and a pin keeps the OS's newest locale
//! aside until it is lifted.

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_locale::{CivilDate, Locale, LocaleChange, LocaleFacts};
use kui_records::{DeltaCapacity, FrameDelta};

use super::TODAY_UNREAD;
use crate::layout::Size;
use crate::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use crate::phase::{
    Body, Config, MeasureCx, PaintCx, Phases, Rd,
    lane::{Measure, Paint},
};
use crate::slots::At;

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

/// What a node reads, and in which lane.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reads {
    Nothing,
    Locale,
    Today,
    /// The zone's count, in Measure: a node that turns stored instants into
    /// local times and sizes them.
    Zone,
}

/// A node that counts its Measure and Paint runs, reading `reads`.
struct Reader {
    reads: Reads,
    measures: Cell<u32>,
    paints: u32,
    /// What its last read saw.
    seen: Cell<Option<(u64, CivilDate, u32)>>,
}

impl Reader {
    const fn new(reads: Reads) -> Self {
        Self {
            reads,
            measures: Cell::new(0),
            paints: 0,
            seen: Cell::new(None),
        }
    }
}

impl Body for Reader {
    fn measure(&self, rd: &Rd<'_, Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        self.measures.set(self.measures.get() + 1);
        if self.reads == Reads::Zone {
            let mut seen = self.seen.get().unwrap_or((0, TODAY_UNREAD, 0));
            seen.2 = rd.zone();
            self.seen.set(Some(seen));
        }
        Size::new(10.0, 10.0)
    }

    fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        let mut seen = self.seen.get().unwrap_or((0, TODAY_UNREAD, 0));
        match self.reads {
            Reads::Locale => seen.0 = rd.locale().epoch(),
            Reads::Today => seen.1 = rd.today(),
            Reads::Nothing | Reads::Zone => {}
        }
        self.seen.set(Some(seen));
    }
}

/// A window of phases on a test clock.
struct W {
    phases: Phases,
    delta: FrameDelta,
    start: Instant,
    frames: u32,
}

impl W {
    fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        phases.set_viewport(320, 240, 1.0);
        let mut w = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            start: Instant::now(),
            frames: 0,
        };
        w.frame();
        w
    }

    fn mount(&mut self, reads: Reads) -> NodeId {
        let mut lease = self.phases.lease();
        let root = lease.root();
        lease
            .mount(
                Some(root),
                At::End,
                // A segment, so it paints.
                MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default()),
                Reader::new(reads),
            )
            .expect("the reader mounts")
    }

    fn frame(&mut self) {
        self.frames += 1;
        self.delta.reset();
        let at = self.start + Duration::from_millis(u64::from(self.frames) * 8);
        let _ = self.phases.frame_sampled(false, at, &mut self.delta);
    }

    /// Frames until the window asks for none, at most 4.
    fn settle(&mut self) {
        for _ in 0..4 {
            if !self.phases.wants_frame() {
                return;
            }
            self.frame();
        }
        panic!("the window still asks for a frame");
    }

    fn runs(&self, node: NodeId) -> (u32, u32) {
        let body = self.phases.body::<Reader>(node).expect("a reader");
        (body.measures.get(), body.paints)
    }

    fn seen(&self, node: NodeId) -> (u64, CivilDate, u32) {
        let body = self.phases.body::<Reader>(node).expect("a reader");
        body.seen.get().expect("it ran")
    }
}

fn german() -> Arc<Locale> {
    Arc::new(
        Locale::builder()
            .id("de_DE", "de", "DE")
            .marks(',', '.')
            .build()
            .0,
    )
}

fn french() -> Arc<Locale> {
    Arc::new(
        Locale::builder()
            .id("fr_FR", "fr", "FR")
            .marks(',', '\u{202f}')
            .build()
            .0,
    )
}

fn day(d: u8) -> CivilDate {
    CivilDate::new(2026, 12, d).expect("a December day")
}

fn facts(locale: &Arc<Locale>, today: CivilDate, zone: u32, seq: u64) -> LocaleFacts {
    LocaleFacts::new(Arc::clone(locale), today, zone, seq)
}

/// A window is born with the ASCII locale, today unread and no pin; its
/// three locals hold the first source ids past the cells', which the read
/// edges' columns hold from the start.
#[test]
fn a_window_is_born_with_the_ascii_facts() {
    let mut w = W::new();
    assert!(Arc::ptr_eq(w.phases.locale(), &Locale::ascii()));
    let lease = w.phases.lease();
    assert_eq!(lease.today(), TODAY_UNREAD);
    assert!(!lease.locale_pinned());
    let facts = w.phases.states.facts();
    let first = facts.locale.src();
    assert_eq!(
        [facts.today.src(), facts.zone.src()],
        [first + 1, first + 2]
    );
    assert_eq!(w.phases.states.sources_end(), first + 3);
    // The read edges' columns hold them from the window's birth, with no
    // state inserted to reserve them: a first read grows no column.
    assert!(w.phases.edges.source_room() >= (first + 3) as usize);
}

/// Test 15's core half: a locale change re-runs the locale's readers in
/// the lane that read it, and no other node; then the window asks for no
/// frame.
#[test]
fn a_change_reruns_its_readers_only() {
    let mut w = W::new();
    let reader = w.mount(Reads::Locale);
    let plain = w.mount(Reads::Nothing);
    w.settle();
    let (before_reader, before_plain) = (w.runs(reader), w.runs(plain));

    let de = german();
    let change = w.phases.set_facts(&facts(&de, TODAY_UNREAD, 0, 1));
    assert_eq!(change, LocaleChange::LOCALE);
    assert!(w.phases.wants_frame());
    w.settle();
    assert_eq!(w.runs(reader), (before_reader.0, before_reader.1 + 1));
    assert_eq!(w.runs(plain), before_plain, "a node that reads no fact");
    assert_eq!(w.seen(reader).0, de.epoch());
    assert!(Arc::ptr_eq(w.phases.locale(), &de));
}

/// A change no node reads marks nothing: no frame (design §6 target 3,
/// council P10). The same facts again change nothing either.
#[test]
fn a_change_no_node_reads_asks_for_no_frame() {
    let mut w = W::new();
    let _plain = w.mount(Reads::Nothing);
    w.settle();

    let change = w.phases.set_facts(&facts(&german(), day(16), 1, 1));
    assert_eq!(
        change,
        LocaleChange::LOCALE
            .union(LocaleChange::TODAY)
            .union(LocaleChange::ZONE)
    );
    assert!(!w.phases.wants_frame(), "no node reads the facts");
    assert!(w.phases.marks.srcs().is_empty(), "the marks were taken");

    let same = w.phases.locale().clone();
    let change = w.phases.set_facts(&facts(&same, day(16), 1, 2));
    assert_eq!(change, LocaleChange::NONE);
    assert!(!w.phases.wants_frame());
}

/// Test 17's core half: a day change re-runs today's readers only, and a
/// zone change the zone's readers only, in Measure for a node that sizes
/// local times; the locale's readers run for neither.
#[test]
fn each_fact_reruns_its_own_readers() {
    let mut w = W::new();
    let locale = w.mount(Reads::Locale);
    let today = w.mount(Reads::Today);
    let zone = w.mount(Reads::Zone);
    w.settle();
    let ascii = Locale::ascii();
    let runs = |w: &W| [w.runs(locale), w.runs(today), w.runs(zone)];

    let before = runs(&w);
    assert_eq!(
        w.phases.set_facts(&facts(&ascii, day(16), 0, 1)),
        LocaleChange::TODAY
    );
    w.settle();
    let after = runs(&w);
    assert_eq!(after[0], before[0], "the locale's reader");
    assert_eq!(after[1].1, before[1].1 + 1, "today's reader paints once");
    assert_eq!(after[2].0, before[2].0, "the zone's reader");
    assert_eq!(w.seen(today).1, day(16));

    let before = after;
    assert_eq!(
        w.phases.set_facts(&facts(&ascii, day(16), 1, 2)),
        LocaleChange::ZONE
    );
    w.settle();
    let after = runs(&w);
    assert_eq!(after[0], before[0], "the locale's reader");
    assert_eq!(after[1], before[1], "today's reader");
    assert_eq!(
        after[2].0,
        before[2].0 + 1,
        "the zone's reader measures once"
    );
    assert_eq!(w.seen(zone).2, 1);
}

/// Council P8: a value at or below the newest applied changes nothing,
/// whatever it holds.
#[test]
fn an_older_value_changes_nothing() {
    let mut w = W::new();
    let reader = w.mount(Reads::Locale);
    w.settle();
    let (de, fr) = (german(), french());
    assert_eq!(
        w.phases.set_facts(&facts(&de, day(16), 0, 5)),
        LocaleChange::LOCALE.union(LocaleChange::TODAY)
    );
    w.settle();
    let runs = w.runs(reader);

    for seq in [4, 5] {
        let change = w.phases.set_facts(&facts(&fr, day(17), 3, seq));
        assert_eq!(change, LocaleChange::NONE, "seq {seq}");
        assert!(!w.phases.wants_frame(), "seq {seq}");
    }
    assert!(Arc::ptr_eq(w.phases.locale(), &de));
    assert_eq!(w.phases.lease().today(), day(16));
    assert_eq!(w.runs(reader), runs);

    assert_eq!(
        w.phases.set_facts(&facts(&fr, day(16), 0, 6)),
        LocaleChange::LOCALE
    );
}

/// Council P5 and test 33 (as cut): a pinned locale ignores the OS's
/// changes, which still move today; unpinning shows the newest OS locale,
/// not the one from before the pin.
#[test]
fn a_pin_keeps_the_os_locale_aside() {
    let mut w = W::new();
    let reader = w.mount(Reads::Locale);
    w.settle();
    let (de, fr) = (german(), french());

    assert!(w.phases.lease().pin_locale(Some(Arc::clone(&de))));
    assert!(w.phases.lease().locale_pinned());
    assert_eq!(w.phases.take_locale_change(), LocaleChange::LOCALE);
    assert_eq!(w.phases.take_locale_change(), LocaleChange::NONE);
    w.settle();
    assert_eq!(w.seen(reader).0, de.epoch());
    let runs = w.runs(reader);

    let change = w.phases.set_facts(&facts(&fr, day(16), 0, 1));
    assert_eq!(change, LocaleChange::TODAY, "the pin holds the locale");
    assert!(!w.phases.wants_frame(), "no node reads today");
    assert!(Arc::ptr_eq(w.phases.locale(), &de));
    assert_eq!(w.runs(reader), runs);

    assert!(w.phases.lease().pin_locale(None));
    assert!(!w.phases.lease().locale_pinned());
    assert!(Arc::ptr_eq(w.phases.locale(), &fr), "the newest OS locale");
    assert_eq!(w.phases.take_locale_change(), LocaleChange::LOCALE);
    w.settle();
    assert_eq!(w.seen(reader).0, fr.epoch());
}

/// A pin to the locale shown, and an unpin with no pin, change nothing and
/// owe the app's handlers nothing.
#[test]
fn a_pin_to_the_shown_locale_changes_nothing() {
    let mut w = W::new();
    let shown = Arc::clone(w.phases.locale());
    assert!(!w.phases.lease().pin_locale(None));
    assert!(!w.phases.lease().pin_locale(Some(shown)));
    assert!(w.phases.lease().locale_pinned());
    assert_eq!(w.phases.take_locale_change(), LocaleChange::NONE);
    assert!(w.phases.marks.srcs().is_empty());
    assert!(
        !w.phases.lease().pin_locale(None),
        "the OS locale is the same"
    );
    assert!(!w.phases.lease().locale_pinned());
}

crate::state! {
    /// Text an app's locale handler writes.
    struct Text {
        label: crate::cells::Local<u32>,
    }
}

/// The app's handlers run once the facts are set, with what moved, and
/// their writes are marked in the same propagation: a write no node reads
/// asks for no frame. Facts that move nothing run them only for what a
/// pin moved.
#[test]
fn a_handlers_write_joins_the_facts_marking() {
    let mut w = W::new();
    let text = w
        .phases
        .lease()
        .insert_state(|cx| Text { label: cx.local(0) });
    let _plain = w.mount(Reads::Nothing);
    w.settle();

    let mut ran = Vec::new();
    let de = german();
    let change = w
        .phases
        .set_facts_then(&facts(&de, TODAY_UNREAD, 0, 1), |mut lease, change| {
            ran.push(change);
            assert!(Arc::ptr_eq(lease.locale(), &de), "the facts are set");
            let _ = lease.update(text, |s, marks| s.label.set(marks, 1));
        });
    assert_eq!(change, LocaleChange::LOCALE);
    assert_eq!(ran, [LocaleChange::LOCALE]);
    assert!(!w.phases.wants_frame(), "no node reads the handler's write");

    let change = w
        .phases
        .set_facts_then(&facts(&de, TODAY_UNREAD, 0, 2), |_, change| {
            ran.push(change)
        });
    assert_eq!(change, LocaleChange::NONE);
    assert_eq!(ran.len(), 1, "nothing moved: no handler");

    assert!(w.phases.lease().pin_locale(Some(french())));
    let change = w
        .phases
        .set_facts_then(&facts(&de, TODAY_UNREAD, 0, 3), |_, change| {
            ran.push(change)
        });
    assert_eq!(change, LocaleChange::LOCALE, "the pin's");
    assert_eq!(ran, [LocaleChange::LOCALE, LocaleChange::LOCALE]);
    assert_eq!(w.phases.take_locale_change(), LocaleChange::NONE);
}

/// Council I1: facts that arrive while other marks wait leave those marks
/// to the frame: a write made for it still reads as marked
/// (`Local::marked`, which an inbox apply reads), and the frame takes the
/// facts' marks with it.
#[test]
fn facts_with_marks_waiting_leave_them_for_the_frame() {
    let mut w = W::new();
    let text = w
        .phases
        .lease()
        .insert_state(|cx| Text { label: cx.local(0) });
    let reader = w.mount(Reads::Locale);
    w.settle();

    let _ = w
        .phases
        .lease()
        .update(text, |s, marks| s.label.set(marks, 1));
    let de = german();
    let change = w.phases.set_facts(&facts(&de, TODAY_UNREAD, 0, 1));
    assert_eq!(change, LocaleChange::LOCALE);
    let label = &w.phases.states.get(text).expect("the state").label;
    assert!(
        label.marked(&w.phases.marks),
        "the write waits for the frame"
    );
    assert!(w.phases.wants_frame());
    w.settle();
    assert_eq!(
        w.seen(reader).0,
        de.epoch(),
        "the frame took the facts' marks"
    );
}
