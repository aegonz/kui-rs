//! MT-2 tests 9-11 (MT-D1 §3.4, §6): the order-free generation rule, with
//! a reference desk local to the test. A desk holds its copy of the
//! ordered `State` (phase and generation), the key map with its
//! generation, and per key a row stamped with the generation of the value
//! it holds. Its rules: R3 (a keyed value is admitted at a generation no
//! older than its row's; an inbox seed only at a newer one), R4 (an
//! ordered event of an older generation is dropped, a newer one cannot
//! come), R5 (a row shows only when the row, the desk and the key map
//! name one generation) and R6 (a generation's key map installs at its
//! first structure event).
//!
//! - Test 9 applies a scripted switch in every interleaving of its two
//!   sinks, checking after each single apply; each broken rule fails the
//!   check it guards.
//! - Test 10 runs a link into a window: the ordered inbox and a latest
//!   map, both owned by one state, under a small ingest budget, through a
//!   reconnect that leaves old-generation keys dirty.
//! - Test 11: a side producer stamping its pushes from the probe never
//!   gets ahead of the desk; a press after a reconnect the window has not
//!   ingested is refused by `fresh_at_press`.

mod common;

use std::collections::BTreeSet;
use std::task::{Context, Poll};
use std::time::Duration;

use common::{Ev, Knobs, Msg, Oops, Req, Rig, Wire, paused_runtime, spec};
use kui_app::testing::{Env, Harness};
use kui_core::cells::Latest;
use kui_core::inbox::{Budget, Inbox, Never};
use kui_core::input::{Event, Handled};
use kui_core::latest_map::{LatestMap, LatestMapTx};
use kui_core::node::NodeFlags;
use kui_core::phase::{Body, Config, EventCx, Marks, StateId};
use kui_tokio::link::{
    Delivery, Gen, Gone, Link, Open, Phase, Probe, Protocol, Retry, Rx, SinkId, State,
    fresh_at_press,
};
use kui_tokio::{Scope, Sender};

/// A symbol: what a key means within one generation.
type Sym = u8;

/// Keys of the test's books.
const KEYS: usize = 8;

/// One key's value, with what it was read as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Quote {
    generation: Gen,
    sym: Sym,
    price: u32,
}

/// A generation's key map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Keys {
    generation: Gen,
    map: [Sym; KEYS],
}

/// Generation `g`'s key map: odd generations map key k to symbol k, even
/// ones remap every key (k to k + 3, mod 8).
fn keys_of(generation: Gen) -> Keys {
    let mut map = [0; KEYS];
    for (key, sym) in map.iter_mut().enumerate() {
        let shift = if generation.0 % 2 == 1 { 0 } else { 3 };
        *sym = ((key + shift) % KEYS) as Sym;
    }
    Keys { generation, map }
}

fn quote(generation: u32, key: usize, price: u32) -> Quote {
    let generation = Gen(generation);
    Quote {
        generation,
        sym: keys_of(generation).map[key],
        price,
    }
}

/// An ordered event: a state, a key map, or a seed of one row.
#[derive(Clone, Copy, Debug, Default)]
enum Ordered {
    #[default]
    None,
    State(State),
    Keys(Keys),
    Seed {
        key: u16,
        quote: Quote,
    },
}

/// The desk's rules, or one broken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rules {
    Sound,
    /// A keyed apply admits only the desk's own generation.
    ApplyAtDeskGen,
    /// Paint shows every row's value.
    AcceptAll,
    /// Paint does not check the key map's generation.
    NoKeysGen,
    /// A seed admits a row's own generation.
    SeedAdmitsEqual,
}

#[derive(Clone, Copy, Debug, Default)]
struct Row {
    generation: Gen,
    quote: Option<Quote>,
}

/// A selection names a key under one key map, and its symbol.
#[derive(Clone, Copy, Debug)]
struct Selection {
    keys: Gen,
    key: usize,
    sym: Sym,
}

/// The reference desk.
#[derive(Clone, Debug)]
struct Desk {
    phase: Phase,
    generation: Gen,
    keys: Keys,
    rows: [Row; KEYS],
    selection: Option<Selection>,
    rules: Rules,
}

impl Desk {
    fn new(rules: Rules) -> Self {
        Self {
            phase: Phase::Connecting,
            generation: Gen(0),
            keys: Keys::default(),
            rows: [Row::default(); KEYS],
            selection: None,
            rules,
        }
    }

    /// R4: an ordered event of an older generation is dropped; a newer
    /// one cannot come (the link stores a generation only once the ordered
    /// sink took it).
    fn admit(&self, generation: Gen) -> bool {
        assert!(
            generation <= self.generation,
            "R4: an ordered event of generation {} ahead of the desk's {}",
            generation.0,
            self.generation.0
        );
        generation == self.generation
    }

    fn ordered(&mut self, ev: Ordered) {
        match ev {
            Ordered::None => {}
            Ordered::State(state) => {
                if state.generation() >= self.generation {
                    self.phase = state.phase();
                    self.generation = state.generation();
                }
            }
            Ordered::Keys(keys) => {
                if self.admit(keys.generation) {
                    self.install(keys);
                }
            }
            Ordered::Seed { key, quote } => {
                if !self.admit(quote.generation) {
                    return;
                }
                let row = &mut self.rows[usize::from(key)];
                let admit = if self.rules == Rules::SeedAdmitsEqual {
                    quote.generation >= row.generation
                } else {
                    quote.generation > row.generation
                };
                if admit {
                    *row = Row {
                        generation: quote.generation,
                        quote: Some(quote),
                    };
                }
            }
        }
    }

    /// R6: the key map installs; the rows already carry their generations.
    /// A selection under another map finds its symbol again.
    fn install(&mut self, keys: Keys) {
        self.keys = keys;
        if let Some(selection) = self.selection
            && selection.keys != keys.generation
        {
            self.selection = keys
                .map
                .iter()
                .position(|&sym| sym == selection.sym)
                .map(|key| Selection {
                    keys: keys.generation,
                    key,
                    sym: selection.sym,
                });
        }
    }

    /// R3: a keyed value.
    fn keyed(&mut self, key: usize, quote: Quote) {
        let row = &mut self.rows[key];
        let admit = match self.rules {
            Rules::ApplyAtDeskGen => quote.generation == self.generation,
            _ => quote.generation >= row.generation,
        };
        if admit {
            *row = Row {
                generation: quote.generation,
                quote: Some(quote),
            };
        }
    }

    /// R5: what row `key` shows.
    fn shown(&self, key: usize) -> Option<Quote> {
        let row = self.rows[key];
        let show = match self.rules {
            Rules::AcceptAll => true,
            Rules::NoKeysGen => row.generation == self.generation,
            _ => row.generation == self.generation && self.generation == self.keys.generation,
        };
        if show { row.quote } else { None }
    }

    /// (iv): every value shown is under its own generation's key map.
    fn shows_only_its_own_keys(&self) -> bool {
        (0..KEYS).all(|key| {
            self.shown(key).is_none_or(|quote| {
                quote.generation == self.keys.generation && quote.sym == self.keys.map[key]
            })
        })
    }
}

/// Test 9's script: a desk Live at generation 1 with every key's value,
/// then, on the ordered sink, `Live{2}`, generation 2's remapped key map
/// and a seed of key 0; on the map, generation 2's values for keys 0-3,
/// generation 1's leftovers for keys 4-7, and a later value for key 0.
fn script(rules: Rules) -> (Desk, Vec<Ordered>, Vec<(usize, Quote)>) {
    let mut desk = Desk::new(rules);
    desk.ordered(Ordered::State(State::new(
        Phase::Live,
        kui_tokio::link::Why::None,
        0,
        Gen(1),
    )));
    desk.ordered(Ordered::Keys(keys_of(Gen(1))));
    for key in 0..KEYS {
        desk.keyed(key, quote(1, key, 10));
    }
    let ordered = vec![
        Ordered::State(State::new(
            Phase::Live,
            kui_tokio::link::Why::None,
            0,
            Gen(2),
        )),
        Ordered::Keys(keys_of(Gen(2))),
        Ordered::Seed {
            key: 0,
            quote: quote(2, 0, 500),
        },
    ];
    let keyed = vec![
        (0, quote(2, 0, 200)),
        (4, quote(1, 4, 11)),
        (1, quote(2, 1, 210)),
        (5, quote(1, 5, 11)),
        (2, quote(2, 2, 220)),
        (6, quote(1, 6, 11)),
        (3, quote(2, 3, 230)),
        (7, quote(1, 7, 11)),
        (0, quote(2, 0, 600)),
    ];
    (desk, ordered, keyed)
}

/// Test 9's checks over every interleaving: the ones that failed.
fn failed_checks(rules: Rules) -> BTreeSet<&'static str> {
    let (start, ordered, keyed) = script(rules);
    let total = ordered.len() + keyed.len();
    let mut failed = BTreeSet::new();
    let mut runs = 0;
    for mask in 0_u32..1 << total {
        if mask.count_ones() as usize != ordered.len() {
            continue;
        }
        runs += 1;
        let mut desk = start.clone();
        let (mut o, mut m) = (0, 0);
        let mut ticked = [false; KEYS];
        let mut map_before_seed = false;
        for at in 0..total {
            if mask & (1 << at) != 0 {
                let ev = ordered[o];
                o += 1;
                if let Ordered::Seed { key, .. } = ev {
                    ticked[usize::from(key)] = true;
                    map_before_seed = desk.rows[usize::from(key)].generation == Gen(2);
                }
                desk.ordered(ev);
            } else {
                let (key, value) = keyed[m];
                m += 1;
                if value.generation == Gen(2) {
                    ticked[key] = true;
                }
                desk.keyed(key, value);
            }
            let live2 = o >= 1;
            let keys2 = o >= 2;
            // (i) no generation-1 value shows after Live{2}.
            if live2 && (0..KEYS).any(|k| desk.shown(k).is_some_and(|q| q.generation == Gen(1))) {
                failed.insert("i");
            }
            if keys2 {
                for (key, &ticked) in ticked.iter().enumerate() {
                    let shown = desk.shown(key);
                    // (ii) a key that ticked in generation 2 shows it.
                    if ticked && shown.is_none_or(|q| q.generation != Gen(2)) {
                        failed.insert("ii");
                    }
                    // (iii) a key silent in generation 2 is blank.
                    if !ticked && shown.is_some() {
                        failed.insert("iii");
                    }
                }
            }
            // (iv) no value under another generation's key map.
            if !desk.shows_only_its_own_keys() {
                failed.insert("iv");
            }
            // (v) the seed never overwrites a newer map value.
            if o >= 3 && map_before_seed && desk.rows[0].quote.is_some_and(|q| q.price == 500) {
                failed.insert("v");
            }
        }
    }
    assert_eq!(runs, 220, "every interleaving of 3 ordered and 9 keyed");
    failed
}

/// Test 9: the sound rules pass every check after every apply of every
/// interleaving; each broken rule fails the check it guards.
#[test]
fn the_order_free_rule_holds_in_every_interleaving() {
    assert_eq!(failed_checks(Rules::Sound), BTreeSet::new());
    let fails = |rules, checks: &[&str]| {
        let failed = failed_checks(rules);
        for check in checks {
            assert!(
                failed.contains(check),
                "{rules:?} passes ({check}): {failed:?}"
            );
        }
    };
    fails(Rules::ApplyAtDeskGen, &["ii"]);
    fails(Rules::AcceptAll, &["i", "iii"]);
    fails(Rules::NoKeysGen, &["iv"]);
    fails(Rules::SeedAdmitsEqual, &["v"]);
}

/// The chain's protocol: every state into the ordered inbox; each
/// generation's first item installs that generation's key map there; an
/// item `Data(k * 1000 + price)` is key k's quote, into the latest map.
struct Chain {
    ordered: Sender<Ordered>,
    quotes: LatestMapTx<u16, Quote>,
    installed: Gen,
}

impl Chain {
    fn push(&mut self, ev: Ordered) {
        assert!(
            self.ordered.try_send_with(|slot| *slot = ev).is_ok(),
            "the test's inbox is large enough"
        );
    }
}

impl Protocol<Wire> for Chain {
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Req {
        Req {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn received(&mut self, rx: Rx, item: &mut Msg) -> Delivery {
        let Msg::Data(v) = *item else {
            return Delivery::Delivered;
        };
        let keys = keys_of(rx.generation);
        if rx.generation != self.installed {
            self.installed = rx.generation;
            self.push(Ordered::Keys(keys));
        }
        let key = (v / 1000) as usize;
        let _ = self.quotes.set(
            key as u16,
            Quote {
                generation: rx.generation,
                sym: keys.map[key],
                price: (v % 1000) as u32,
            },
        );
        Delivery::Delivered
    }

    fn state(&mut self, state: State) -> Delivery {
        self.push(Ordered::State(state));
        Delivery::Delivered
    }

    fn poll_space(&mut self, _sink: SinkId, _cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        Poll::Ready(Ok(()))
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        Delivery::Delivered
    }
}

/// Which sink an apply came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sink {
    Ordered,
    Map,
}

/// The window's state: the desk, and the sinks' applies in order.
struct Board {
    desk: Desk,
    applies: Vec<Sink>,
}

fn apply_ordered(board: &mut Board, _marks: &mut Marks, ev: &mut Ordered) {
    board.applies.push(Sink::Ordered);
    board.desk.ordered(*ev);
}

fn apply_quote(board: &mut Board, _marks: &mut Marks, key: u16, quote: Quote) {
    board.applies.push(Sink::Map);
    board.desk.keyed(usize::from(key), quote);
}

/// Test 10: a link into a window's ordered inbox and latest map, both
/// owned by one state, with an ingest budget of 2 events a frame, so the
/// sinks take turns going first and the map is cut across frames. A
/// reconnect leaves generation 1's keys dirty in the map. After every
/// frame no row shows a value under another generation's key map, and the
/// selection keeps naming its symbol; both sink orders ran. The control:
/// an ink that reads the published `Latest` instead of the desk shows a
/// value under the wrong key map in a frame the budget cut.
#[test]
fn the_order_free_rule_holds_through_a_window() {
    let config = Config {
        ingest: Budget::events(2),
        ..Config::default()
    };
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    let changes = harness.core().changes().clone();
    let (inbox, ordered_tx) = Inbox::new(&changes, 64, Never);
    let (map, quotes) = LatestMap::new(&changes, KEYS, Quote::default());
    let (latest, latest_tx) = harness.latest(State::START);
    let board = harness.edit(|lease| {
        let st = lease.insert_state(|_| Board {
            desk: Desk::new(Rules::Sound),
            applies: Vec::new(),
        });
        lease.own_inbox(inbox, st, apply_ordered);
        lease.own_latest_map(map, st, apply_quote);
        st
    });
    let rt = paused_runtime();
    let scope = Scope::new(rt.handle());
    let wire = Wire::new();
    let first = wire.open();
    let second = wire.open();
    let chain = Chain {
        ordered: Sender::new(ordered_tx),
        quotes,
        installed: Gen(0),
    };
    let _link = Link::open(&scope, wire.clone(), chain, 1, spec().publish(latest_tx))
        .expect("an open scope");
    let run = |d: Duration| {
        rt.block_on(async { tokio::time::sleep(d).await });
        rt.block_on(async {
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
        });
    };
    let mut watch = Watch::default();

    run(Duration::ZERO);
    first.data((0..KEYS as u64).map(|key| key * 1000 + 10 + key));
    run(Duration::ZERO);
    watch.frames(&mut harness, board, &latest, 2);
    harness.edit(|lease| {
        lease
            .update(board, |board, _| {
                board.desk.selection = Some(Selection {
                    keys: Gen(1),
                    key: 5,
                    sym: 5,
                });
            })
            .expect("the board");
    });
    watch.frames(&mut harness, board, &latest, 1);
    // The reconnect, with keys still dirty from generation 1.
    first.fail(Oops(1));
    run(Duration::from_secs(2));
    assert_eq!(wire.connects(), 2);
    // Generation 2 ticks keys 4 and 5, dirty from generation 1 and next
    // in the map's turn, and key 0; keys 6 and 7 stay dirty with
    // generation 1's values.
    second.data([4, 5, 0].map(|key: u64| key * 1000 + 200 + key));
    run(Duration::ZERO);
    watch.frames(&mut harness, board, &latest, 16);

    let desk = harness.edit(|lease| lease.state(board).expect("the board").desk.clone());
    assert_eq!((desk.generation, desk.keys.generation), (Gen(2), Gen(2)));
    for key in 0..KEYS {
        let shown = desk.shown(key);
        if matches!(key, 0 | 4 | 5) {
            assert_eq!(shown.map(|q| q.price), Some(200 + key as u32), "key {key}");
        } else {
            assert_eq!(shown, None, "key {key} is silent in generation 2");
        }
    }
    let selection = desk.selection.expect("the selection");
    assert_eq!(
        (selection.keys, selection.key, selection.sym),
        (Gen(2), 2, 5)
    );
    assert!(
        watch.firsts.contains(&Sink::Ordered) && watch.firsts.contains(&Sink::Map),
        "both orders ran: {:?}",
        watch.firsts
    );
    assert!(
        watch.naive_wrong > 0,
        "control: the Latest-reading ink never showed a wrong value"
    );
}

/// What test 10 saw over its frames.
#[derive(Default)]
struct Watch {
    /// Each frame's first apply: the sink that frame's ingest took first.
    firsts: Vec<Sink>,
    /// Frames in which the Latest-reading ink showed a value under the
    /// wrong key map or generation.
    naive_wrong: u32,
}

impl Watch {
    /// Steps `frames` frames, checking the desk after each.
    fn frames(
        &mut self,
        harness: &mut Harness,
        board: StateId<Board>,
        latest: &Latest<State>,
        frames: u32,
    ) {
        for _ in 0..frames {
            harness.step();
            let (desk, applies, published) = harness.edit(|lease| {
                let published = latest.get(lease);
                lease
                    .update(board, |board, _| {
                        (
                            board.desk.clone(),
                            std::mem::take(&mut board.applies),
                            published,
                        )
                    })
                    .expect("the board")
            });
            if let Some(&first) = applies.first() {
                self.firsts.push(first);
            }
            assert!(
                desk.shows_only_its_own_keys(),
                "a value under another generation's key map: {desk:?}"
            );
            if let Some(selection) = desk.selection {
                assert_eq!(selection.sym, 5, "the selection names its symbol");
                if selection.keys == desk.keys.generation {
                    assert_eq!(desk.keys.map[selection.key], selection.sym);
                }
            }
            // The control: shown when the Latest is Live at the row's
            // generation, with no desk and no key map.
            let naive_wrong = (0..KEYS).any(|key| {
                let row = desk.rows[key];
                published.is_live()
                    && row.generation == published.generation()
                    && row.quote.is_some_and(|q| {
                        q.generation != desk.keys.generation || q.sym != desk.keys.map[key]
                    })
            });
            self.naive_wrong += u32::from(naive_wrong);
        }
    }
}

/// A value the side producer pushed.
const SIDE: u64 = u64::MAX;

/// R4 over what the inbox gave: no value of a generation the desk has not
/// reached, the side producer's included.
fn never_ahead_of_the_desk(seen: &[Ev]) {
    let mut desk = Gen(0);
    for (at, ev) in seen.iter().enumerate() {
        match *ev {
            Ev::State(state) => desk = desk.max(state.generation()),
            Ev::Data { v, generation, .. } => assert!(
                generation <= desk,
                "event {at}: {} of generation {} ahead of the desk's {}",
                if v == SIDE {
                    "the side producer's push"
                } else {
                    "a value"
                },
                generation.0,
                desk.0
            ),
            Ev::Filler => {}
        }
    }
}

/// How the link's `Live{1}` waits when the side producer reads.
#[derive(Clone, Copy, Debug)]
enum During {
    /// The open, with the inbox full.
    FullOpen,
    /// Then a wake.
    Woke,
    /// Then a want.
    Want,
    /// Then the stale clock, with a silent server.
    Stale,
}

/// Test 11: a side producer that stamps its pushes with the probe's
/// generation, pushing into each slot the drain frees before the link
/// runs, during a full-inbox open and during test 8's (a)-(c), never
/// pushes a generation the desk has not reached.
#[test]
fn a_side_producer_reading_the_probe_never_gets_ahead() {
    for during in [During::FullOpen, During::Woke, During::Want, During::Stale] {
        let wire = Wire::new();
        let old = wire.open();
        let new = wire.open();
        let spec = spec().stale_after(Some(Duration::from_secs(2)));
        let mut rig = Rig::new(wire.clone(), spec, 2, Knobs::default());
        rig.fill();
        rig.settle();
        old.data([1]);
        match during {
            During::FullOpen => {}
            During::Woke => rig.link().woke(),
            During::Want => rig.link().set_want(2).expect("the link runs"),
            During::Stale => rig.run(Duration::from_secs(3)),
        }
        rig.settle();
        new.data([2]);
        // Two slots freed at a time: the side producer takes one, the
        // link the other.
        for _ in 0..12 {
            rig.drain_quiet(2);
            let generation = rig.state().generation();
            let side = Ev::Data {
                v: SIDE,
                generation,
                n: 0,
            };
            assert!(
                rig.side.try_push(side).is_ok(),
                "{during:?}: the freed slot"
            );
            rig.settle();
        }
        rig.drain_all();
        assert!(rig.data().iter().any(|&(v, _)| v != SIDE), "{during:?}");
        never_ahead_of_the_desk(&rig.seen);
    }
}

/// The press's state: the desk's copy of the ordered state, the row's and
/// the key map's generations, and the link's probe.
struct Guard {
    probe: Probe,
    phase: Phase,
    generation: Gen,
    row: Gen,
    keys: Gen,
}

fn apply_guard(guard: &mut Guard, _marks: &mut Marks, ev: &mut Ev) {
    match *ev {
        Ev::State(state) if state.generation() >= guard.generation => {
            guard.phase = state.phase();
            guard.generation = state.generation();
        }
        // The generation's first value installs its keys too (R6).
        Ev::Data { generation, .. } if generation == guard.generation => {
            guard.row = generation;
            guard.keys = generation;
        }
        _ => {}
    }
}

/// A plain node that, at each press, asks `fresh_at_press` through the
/// press's lease.
#[derive(Default)]
struct Press {
    guard: Option<StateId<Guard>>,
    verdicts: Vec<bool>,
}

impl Body for Press {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        if let (Event::Down { .. }, Some(guard)) = (event, self.guard) {
            let guard = cx.lease().state(guard).expect("the guard");
            self.verdicts.push(fresh_at_press(
                &guard.probe,
                (guard.phase, guard.generation),
                guard.row,
                guard.keys,
            ));
        }
        Handled::Yes
    }
}

/// Test 11: a press after a reconnect the window has not ingested is
/// refused; once the new generation's state and first value are applied,
/// one is taken. The press reads the window's state through
/// `EventCx::lease` and `Lease::state`.
#[test]
fn a_press_after_an_uningested_reconnect_is_refused() {
    let mut harness = Harness::new(Env::PANEL, Press::default());
    let changes = harness.core().changes().clone();
    let (inbox, tx) = Inbox::new(&changes, 16, Never);
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let knobs = Knobs {
        retry: |_, _| Retry::Now,
        ..Knobs::default()
    };
    let mut rig = Rig::with_inbox(wire.clone(), spec(), None, tx, changes, knobs);
    let probe = rig.link().probe().clone();
    let root = harness.root();
    harness.edit(|lease| {
        let st = lease.insert_state(|_| Guard {
            probe,
            phase: Phase::Connecting,
            generation: Gen(0),
            row: Gen(0),
            keys: Gen(0),
        });
        lease.own_inbox(inbox, st, apply_guard);
        lease.body_mut::<Press>(root).expect("the press").guard = Some(st);
        lease.set_flags(root, NodeFlags::POINTER).expect("the root");
    });
    harness.steps(4);
    let press = |harness: &mut Harness| {
        harness.pointer_click(100.0, 50.0);
        harness.steps(2);
        let body = harness.body::<Press>(harness.root()).expect("the press");
        *body.verdicts.last().expect("a press")
    };

    rig.settle();
    old.data([1]);
    rig.settle();
    harness.steps(2);
    assert!(press(&mut harness), "a press on a fresh, ingested row");
    // A reconnect: the probe reads the new generation Live at once.
    old.finish();
    rig.settle();
    new.data([2]);
    rig.settle();
    assert_eq!(rig.state().generation(), Gen(2));
    assert!(rig.state().is_live());
    assert!(
        !press(&mut harness),
        "the press goes before the frame's ingest: the desk is behind"
    );
    harness.steps(2);
    assert!(press(&mut harness), "once ingested");
    let verdicts = harness
        .body::<Press>(harness.root())
        .expect("the press")
        .verdicts
        .len();
    assert_eq!(verdicts, 3);
}
