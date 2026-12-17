//! The window's locale facts, headless, through the real window loop
//! (design 1.9 §3.4, the L4b council's L4b-1 tests): the host's
//! `WindowEvent::LocaleChanged` reaching a window's nodes and its
//! `on_locale` handlers.
//!
//! - A change no node reads builds nothing and presents nothing, a locale's
//!   and a day's alike; its handlers still run.
//! - The first frame that reads a fact allocates nothing: the read edges'
//!   columns were sized for the facts as the window was made.
//! - A node that sizes local times reads the zone's count, and follows a
//!   zone change in Measure with no wall-clock flag.
//! - A pin holds through the OS's changes, which today still follows, and
//!   unpinning shows the newest OS locale; a pin made in setup holds
//!   through the first facts and runs no handler.
//! - An older value changes nothing and runs no handler.
//! - A handler redoes text it formatted outside a phase.
//! - A covered window applies the change with no frame, and shows it when
//!   it uncovers.
//! - The facts keep their order with input: a click that came before them
//!   is dispatched under the old facts, before the handlers run.
//!
//! Two of the design's harness rows (§6.1) are here, gated exactly:
//! `core/locale_change_1k` (a locale change visits the 1,000 nodes that
//! read it, in Measure and in Paint, and no other of the 2,000; a second
//! change allocates nothing) and `core/day_change` (a day change visits the
//! today readers only). Each prints its change frame's time, recorded.

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kui_app::testing::{Env, Harness};
use kui_app::{LocaleCx, SetupCx};
use kui_core::cells::Local;
use kui_core::input::{Event, Handled};
use kui_core::layout::Size;
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Body, Config, EventCx, MEASURE, MeasureCx, PAINT, PaintCx, Rd, StateId, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::Counting;
use kui_host::event::WindowEvent;
use kui_locale::{CivilDate, Locale, LocaleChange, LocaleFacts};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

type Log = Arc<Mutex<Vec<String>>>;

kui_core::state! {
    /// Text a setup and a locale handler format outside a phase.
    struct Labels {
        label: Local<String>,
        /// A local no node reads until a test's control reads it.
        spare: Local<u32>,
    }
}

/// A root that logs each press.
struct Root {
    log: Log,
}

impl Body for Root {
    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let Event::Down { .. } = event {
            self.log.lock().expect("log").push("down".to_owned());
            return Handled::Yes;
        }
        Handled::No
    }
}

/// What a [`Reader`] reads.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Reads {
    /// Nothing yet: a node that starts reading later.
    Nothing,
    /// The locale's id, in Paint.
    Locale,
    /// The locale's decimal mark in Measure and its id in Paint: a figure,
    /// whose size and text the locale sets.
    Figure,
    /// Today, in Paint: a relative-day label.
    Today,
    /// The zone's count, in Measure.
    Zone,
    /// The labels' text, in Paint.
    Label(StateId<Labels>),
    /// The labels' spare local, in Paint.
    Spare(StateId<Labels>),
}

/// A node that counts its Measure and Paint runs and keeps what it read.
struct Reader {
    reads: Reads,
    measures: Cell<u32>,
    paints: u32,
    locale: String,
    zone: Cell<u32>,
    label: String,
}

impl Reader {
    fn new(reads: Reads) -> Self {
        Self {
            reads,
            measures: Cell::new(0),
            paints: 0,
            // Room for any text a test shows, so a read allocates nothing.
            locale: String::with_capacity(32),
            zone: Cell::new(0),
            label: String::with_capacity(32),
        }
    }
}

impl Body for Reader {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        self.measures.set(self.measures.get() + 1);
        match self.reads {
            Reads::Zone => self.zone.set(rd.zone()),
            Reads::Figure => {
                let _ = rd.locale().decimal();
            }
            _ => {}
        }
        Size::new(10.0, 10.0)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        match self.reads {
            Reads::Today => {
                let _ = rd.today();
            }
            Reads::Locale | Reads::Figure => {
                let id = rd.locale().id();
                if self.locale != id {
                    self.locale.clear();
                    self.locale.push_str(id);
                }
            }
            Reads::Label(labels) => {
                let text = rd.local(&rd.state(labels).label);
                if self.label != *text {
                    self.label.clear();
                    self.label.push_str(text);
                }
            }
            Reads::Spare(labels) => {
                let _ = rd.local(&rd.state(labels).spare);
            }
            Reads::Nothing | Reads::Zone => {}
        }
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

/// What a locale handler logs for `change`.
fn line(change: LocaleChange) -> String {
    let mut out = String::from("locale");
    for (moved, name) in [
        (change.locale(), " locale"),
        (change.today(), " today"),
        (change.zone(), " zone"),
    ] {
        if moved {
            out.push_str(name);
        }
    }
    out
}

/// The label a handler formats from the locale: a decimal number.
fn label(locale: &Locale) -> String {
    format!("1{}5", locale.decimal())
}

/// A window whose root logs presses, with a locale handler that logs each
/// change and redoes the labels; `pin` is pinned in setup.
fn window(pin: Option<Arc<Locale>>) -> (Harness, Log, StateId<Labels>) {
    let log = Log::default();
    let ids = Arc::new(Mutex::new(None));
    let (in_setup, id_out) = (Arc::clone(&log), Arc::clone(&ids));
    let setup = move |cx: &mut SetupCx<'_>| {
        if let Some(pin) = pin {
            assert!(cx.pin_locale(Some(pin)));
        }
        let text = label(cx.locale());
        let labels = cx.insert_state(|cx| Labels {
            label: cx.local(text),
            spare: cx.local(0),
        });
        let root = cx.root();
        cx.set_flags(root, NodeFlags::POINTER)
            .expect("the root takes the pointer");
        *id_out.lock().expect("ids") = Some(labels);
        let handled = Arc::clone(&in_setup);
        cx.on_locale(move |cx: &mut LocaleCx<'_>| {
            handled.lock().expect("log").push(line(cx.change()));
            let text = label(cx.locale());
            cx.update(labels, |s, marks| s.label.set(marks, text));
        });
        Root { log: in_setup }
    };
    let harness = Harness::with_root(Env::PANEL, Config::default(), setup);
    let labels = ids.lock().expect("ids").expect("setup ran");
    (harness, log, labels)
}

/// A window with no locale handler and no state: the rows' window, so a
/// step counts the core's allocations and no app code's.
fn bare() -> Harness {
    Harness::with_root(Env::PANEL, Config::default(), |_: &mut SetupCx<'_>| Root {
        log: Log::default(),
    })
}

fn mount(harness: &mut Harness, reads: Reads) -> NodeId {
    harness.edit(|lease| {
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
    })
}

fn reader(harness: &Harness, node: NodeId) -> &Reader {
    harness.body::<Reader>(node).expect("a reader")
}

fn taken(log: &Log) -> Vec<String> {
    std::mem::take(&mut *log.lock().expect("log"))
}

/// Council P10: a locale change and a day change that no node reads build
/// nothing and present nothing; the handlers still run.
#[test]
fn a_change_no_node_reads_builds_and_presents_nothing() {
    let (mut harness, log, _) = window(None);
    let _ = harness.steps(3);
    assert!(taken(&log).is_empty(), "no change yet");

    let de = german();
    harness.locale(facts(&de, day(16), 0, 1));
    let step = harness.steps(4);
    assert_eq!(taken(&log), ["locale locale today"]);
    assert_eq!((step.builds, step.frames), (0, 0), "{step:?}");

    harness.locale(facts(&de, day(17), 0, 2));
    let step = harness.steps(4);
    assert_eq!(taken(&log), ["locale today"]);
    assert_eq!((step.builds, step.frames), (0, 0), "{step:?}");
}

/// Council R1: the first frame that reads a fact allocates nothing, as the
/// first that reads an app's local no node read before: the read edges'
/// per-source columns already hold both ids. Each read follows a frame
/// that mounted, whose room in the edge arenas (one fresh span of each
/// class) is what a first read takes. A window with no state is covered by
/// `Phases::new`'s pinned room in kui-core, which counts the columns.
#[test]
fn the_first_read_of_the_facts_allocates_nothing() {
    let (mut harness, _, labels) = window(None);
    let _warm = mount(&mut harness, Reads::Label(labels));
    let spare = mount(&mut harness, Reads::Nothing);
    let _ = harness.steps(4);

    // The control: a first read of an app's local no node read before.
    harness.edit_body::<Reader, _>(spare, PAINT_LANE, |r| r.reads = Reads::Spare(labels));
    let step = harness.step();
    assert_eq!(step.builds, 1);
    assert_eq!(step.allocs.allocs(), 0, "the control: {:?}", step.allocs);

    let locale = mount(&mut harness, Reads::Nothing);
    let _ = harness.steps(4);
    harness.edit_body::<Reader, _>(locale, PAINT_LANE, |r| r.reads = Reads::Locale);
    let step = harness.step();
    assert_eq!(step.builds, 1);
    assert_eq!(reader(&harness, locale).locale, Locale::ascii().id());
    assert_eq!(
        step.allocs.allocs(),
        0,
        "the facts' first read: {:?}",
        step.allocs
    );
}

const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// Council P6: a node that sizes local times reads the zone's count and
/// re-runs its Measure on a zone change, with no wall-clock flag; the
/// locale's reader does not run.
#[test]
fn a_reader_of_the_zone_follows_a_zone_change() {
    let (mut harness, log, _) = window(None);
    let zone = mount(&mut harness, Reads::Zone);
    let locale = mount(&mut harness, Reads::Locale);
    let _ = harness.steps(4);
    let measures = reader(&harness, zone).measures.get();
    let paints = reader(&harness, locale).paints;

    harness.locale(facts(&Locale::ascii(), day(16), 1, 1));
    let step = harness.steps(4);
    assert_eq!(taken(&log), ["locale today zone"]);
    assert_eq!(step.builds, 1, "{step:?}");
    assert_eq!(reader(&harness, zone).measures.get(), measures + 1);
    assert_eq!(reader(&harness, zone).zone.get(), 1);
    assert_eq!(
        reader(&harness, locale).paints,
        paints,
        "the locale's reader"
    );
}

/// Council P5 and test 33 (as cut): a pin shows its locale and runs the
/// handlers; the OS's change holds it, moving today only; unpinning shows
/// the newest OS locale and runs them again.
#[test]
fn unpinning_shows_the_newest_os_locale() {
    let (mut harness, log, _) = window(None);
    let node = mount(&mut harness, Reads::Locale);
    let _ = harness.steps(4);
    let (de, fr) = (german(), french());

    assert!(harness.edit(|lease| lease.pin_locale(Some(Arc::clone(&de)))));
    assert_eq!(taken(&log), ["locale locale"]);
    let _ = harness.steps(2);
    assert_eq!(reader(&harness, node).locale, "de_DE");

    harness.locale(facts(&fr, day(16), 0, 1));
    let step = harness.steps(4);
    assert_eq!(taken(&log), ["locale today"]);
    assert_eq!(step.builds, 0, "no node reads today: {step:?}");
    assert_eq!(reader(&harness, node).locale, "de_DE");

    assert!(harness.edit(|lease| lease.pin_locale(None)));
    assert_eq!(taken(&log), ["locale locale"]);
    let _ = harness.steps(2);
    assert_eq!(
        reader(&harness, node).locale,
        "fr_FR",
        "the newest OS locale"
    );
}

/// A pin set in setup runs no handler, and holds through the first facts
/// the host sends, which move today only.
#[test]
fn the_first_facts_do_not_override_a_pin_set_in_setup() {
    let de = german();
    let (mut harness, log, labels) = window(Some(Arc::clone(&de)));
    let node = mount(&mut harness, Reads::Locale);
    let shown = mount(&mut harness, Reads::Label(labels));
    let _ = harness.steps(4);
    assert!(taken(&log).is_empty(), "the setup's pin runs no handler");
    assert_eq!(reader(&harness, node).locale, "de_DE");
    assert_eq!(
        reader(&harness, shown).label,
        "1,5",
        "setup formatted with it"
    );

    harness.locale(facts(&Locale::ascii(), day(16), 0, 1));
    let _ = harness.steps(4);
    assert_eq!(taken(&log), ["locale today"]);
    assert_eq!(reader(&harness, node).locale, "de_DE");
    assert!(harness.edit(|lease| lease.locale_pinned()));
}

/// Council P8: facts older than the newest applied change nothing, build
/// nothing and run no handler.
#[test]
fn an_older_value_runs_no_handler() {
    let (mut harness, log, _) = window(None);
    let node = mount(&mut harness, Reads::Locale);
    let _ = harness.steps(4);

    harness.locale(facts(&german(), day(16), 0, 2));
    let _ = harness.steps(4);
    assert_eq!(taken(&log), ["locale locale today"]);
    assert_eq!(reader(&harness, node).locale, "de_DE");

    harness.locale(facts(&french(), day(17), 1, 1));
    let step = harness.steps(4);
    assert!(taken(&log).is_empty(), "no handler ran");
    assert_eq!(step.builds, 0, "{step:?}");
    assert_eq!(reader(&harness, node).locale, "de_DE");
}

/// A handler redoes text it formatted outside a phase: the node that shows
/// it repaints with the new locale's decimal mark.
#[test]
fn a_handler_redoes_text_formatted_outside_a_phase() {
    let (mut harness, log, labels) = window(None);
    let node = mount(&mut harness, Reads::Label(labels));
    let _ = harness.steps(4);
    assert_eq!(reader(&harness, node).label, "1.5");

    harness.locale(facts(&german(), day(16), 0, 1));
    let step = harness.steps(4);
    assert_eq!(taken(&log), ["locale locale today"]);
    assert_eq!(step.builds, 1, "{step:?}");
    assert_eq!(reader(&harness, node).label, "1,5");
}

/// A covered window applies the change and runs its handlers with no
/// frame; the frame that shows it comes when the window uncovers.
#[test]
fn a_covered_window_shows_the_change_when_it_uncovers() {
    let (mut harness, log, _) = window(None);
    let node = mount(&mut harness, Reads::Locale);
    let _ = harness.steps(4);
    harness.send(WindowEvent::Occluded { occluded: true });
    let now = harness.now();
    harness.run_until(now);
    let (builds, presents) = (harness.core().builds(), harness.presents());
    let paints = reader(&harness, node).paints;

    harness.locale(facts(&german(), day(16), 0, 1));
    let _ = harness.steps(4);
    assert_eq!(taken(&log), ["locale locale today"], "the handlers ran");
    assert_eq!(harness.core().builds(), builds, "with no frame");
    assert_eq!(harness.presents(), presents);
    assert_eq!(reader(&harness, node).paints, paints);

    harness.send(WindowEvent::Occluded { occluded: false });
    let shown = harness.steps(2);
    assert!(shown.builds >= 1, "the uncover's frame shows it: {shown:?}");
    assert_eq!(reader(&harness, node).locale, "de_DE");
}

/// Council P17: a click that came before the facts is dispatched before
/// the handlers run, though input otherwise waits for the frame's produce
/// point; one that came after them, after.
#[test]
fn the_facts_keep_their_order_with_input() {
    let (mut harness, log, _) = window(None);
    let _ = harness.steps(3);

    harness.pointer_click(100.0, 100.0);
    harness.locale(facts(&german(), day(16), 0, 1));
    harness.step();
    assert_eq!(taken(&log), ["down", "locale locale today"]);

    harness.locale(facts(&french(), day(16), 0, 2));
    harness.pointer_click(100.0, 100.0);
    harness.step();
    assert_eq!(taken(&log), ["locale locale", "down"]);
}

/// Mount `n` readers of `reads` under the root, in one edit.
fn mount_many(harness: &mut Harness, reads: Reads, n: usize) {
    harness.edit(|lease| {
        let root = lease.root();
        for _ in 0..n {
            lease
                .mount(
                    Some(root),
                    At::End,
                    // A segment, so it paints.
                    MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default()),
                    Reader::new(reads),
                )
                .expect("the reader mounts");
        }
    });
}

/// The design's `core/locale_change_1k` row (§6.1): 1,000 figures that
/// read the locale and 1,000 labels that read no fact. A locale change
/// runs Measure and Paint for the 1,000 figures and no other node; the next
/// frame builds nothing; a second change allocates nothing on the UI
/// thread. The change frame's time is printed, recorded, not gated.
#[test]
fn core_locale_change_1k() {
    let mut harness = bare();
    mount_many(&mut harness, Reads::Figure, 1_000);
    mount_many(&mut harness, Reads::Nothing, 1_000);
    let _ = harness.steps(4);

    let mut seq = 0;
    for (round, locale) in [german(), french(), german()].iter().enumerate() {
        seq += 1;
        harness.locale(facts(locale, day(16), 0, seq));
        let started = Instant::now();
        let step = harness.step();
        let took = started.elapsed();
        assert_eq!(step.builds, 1, "round {round}: {step:?}");
        assert_eq!(step.visits.lane(MEASURE), 1_000, "round {round}: Measure");
        assert_eq!(step.visits.lane(PAINT), 1_000, "round {round}: Paint");
        if round > 0 {
            assert_eq!(step.allocs.allocs(), 0, "round {round}: {:?}", step.allocs);
        }
        let after = harness.steps(4);
        assert_eq!(after.builds, 0, "round {round}: then idle");
        eprintln!(
            "[row] core/locale_change_1k round={round} change_frame_us={:.1}",
            took.as_secs_f64() * 1e6
        );
    }
}

/// The design's `core/day_change` row (§6.1): 1,000 figures that read the
/// locale and 10 relative-day labels that read today. A day change runs
/// Paint for the 10 and no other node, and runs no Measure.
#[test]
fn core_day_change() {
    let mut harness = bare();
    mount_many(&mut harness, Reads::Figure, 1_000);
    mount_many(&mut harness, Reads::Today, 10);
    let _ = harness.steps(4);
    harness.locale(facts(&Locale::ascii(), day(16), 0, 1));
    let _ = harness.steps(4);

    harness.locale(facts(&Locale::ascii(), day(17), 0, 2));
    let started = Instant::now();
    let step = harness.step();
    let took = started.elapsed();
    assert_eq!(step.builds, 1, "{step:?}");
    assert_eq!(step.visits.lane(MEASURE), 0, "Measure");
    assert_eq!(step.visits.lane(PAINT), 10, "Paint: the today readers");
    assert_eq!(step.allocs.allocs(), 0, "{:?}", step.allocs);
    eprintln!(
        "[row] core/day_change change_frame_us={:.1}",
        took.as_secs_f64() * 1e6
    );
}
