//! MT-2 tests 9-11 and MT-3 tests 2, 7 and 8 (MT-D1 §3.4, §6): the
//! order-free generation rule, with a reference desk local to the test. A
//! desk holds its copy of the ordered `State` (phase and generation), the
//! key map with its generation, and per key a row stamped with the
//! generation of the value it holds. Its rules: R3 (a keyed value is
//! admitted at a generation no older than its row's; an inbox seed only at
//! a newer one), R4 (an ordered event of an older generation is dropped, a
//! newer one cannot come), R5 (a row shows only when the row, the desk and
//! the key map name one generation; a key map declared unchanged from the
//! generation before also shows that generation's rows, in stale ink) and
//! R6 (a generation's key map installs at its first structure event).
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
//! - MT-3 test 2 counts the frames a switch leaves a row blank, test 7
//!   replays a real switch's deliveries in every interleaving of its two
//!   sinks, and test 8 renews a stream by an equal want and by a
//!   `token_expired`-style end.

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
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
    ClassifyCx, Delivery, End, Gen, Gone, Link, Open, Phase, Probe, Protocol, Retry, Rx, SinkId,
    State, fresh_at_press,
};
use kui_tokio::{Scope, Sender};

/// A symbol: what a key means within one generation.
type Sym = u8;

/// Keys of the test's table.
const KEYS: usize = 8;

/// One key's value, with what it was read as.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sample {
    generation: Gen,
    sym: Sym,
    level: u32,
}

/// A generation's key map.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Keys {
    generation: Gen,
    map: [Sym; KEYS],
    /// Declared unchanged from the generation before (an equal-want
    /// renewal, G5): that generation's rows show, in stale ink.
    stable: bool,
}

impl Keys {
    /// Whether a value of `generation` is under this map (R5).
    fn holds(&self, generation: Gen) -> bool {
        generation == self.generation || (self.stable && generation.0 + 1 == self.generation.0)
    }
}

/// Generation `g`'s key map: odd generations map key k to symbol k, even
/// ones remap every key (k to k + 3, mod 8).
fn keys_of(generation: Gen) -> Keys {
    let mut map = [0; KEYS];
    for (key, sym) in map.iter_mut().enumerate() {
        let shift = if generation.0 % 2 == 1 { 0 } else { 3 };
        *sym = ((key + shift) % KEYS) as Sym;
    }
    Keys {
        generation,
        map,
        stable: false,
    }
}

fn sample(generation: u32, key: usize, level: u32) -> Sample {
    let generation = Gen(generation);
    Sample {
        generation,
        sym: keys_of(generation).map[key],
        level,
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
        sample: Sample,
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
    sample: Option<Sample>,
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
            Ordered::Seed { key, sample } => {
                if !self.admit(sample.generation) {
                    return;
                }
                let row = &mut self.rows[usize::from(key)];
                let admit = if self.rules == Rules::SeedAdmitsEqual {
                    sample.generation >= row.generation
                } else {
                    sample.generation > row.generation
                };
                if admit {
                    *row = Row {
                        generation: sample.generation,
                        sample: Some(sample),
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
    fn keyed(&mut self, key: usize, sample: Sample) {
        let row = &mut self.rows[key];
        let admit = match self.rules {
            Rules::ApplyAtDeskGen => sample.generation == self.generation,
            _ => sample.generation >= row.generation,
        };
        if admit {
            *row = Row {
                generation: sample.generation,
                sample: Some(sample),
            };
        }
    }

    /// R5: what row `key` shows. A row one generation behind under a map
    /// declared unchanged shows in stale ink (its sample's generation is
    /// older than the desk's).
    fn shown(&self, key: usize) -> Option<Sample> {
        let row = self.rows[key];
        let show = match self.rules {
            Rules::AcceptAll => true,
            Rules::NoKeysGen => row.generation == self.generation,
            _ => self.generation == self.keys.generation && self.keys.holds(row.generation),
        };
        if show { row.sample } else { None }
    }

    /// (iv): every value shown is under its own generation's key map, or
    /// one declared unchanged from it.
    fn shows_only_its_own_keys(&self) -> bool {
        (0..KEYS).all(|key| {
            self.shown(key).is_none_or(|sample| {
                self.keys.holds(sample.generation) && sample.sym == self.keys.map[key]
            })
        })
    }
}

/// Test 9's script: a desk Live at generation 1 with every key's value,
/// then, on the ordered sink, `Live{2}`, generation 2's remapped key map
/// and a seed of key 0; on the map, generation 2's values for keys 0-3,
/// generation 1's leftovers for keys 4-7, and a later value for key 0.
fn script(rules: Rules) -> (Desk, Vec<Ordered>, Vec<(usize, Sample)>) {
    let mut desk = Desk::new(rules);
    desk.ordered(Ordered::State(State::new(
        Phase::Live,
        kui_tokio::link::Why::None,
        0,
        Gen(1),
    )));
    desk.ordered(Ordered::Keys(keys_of(Gen(1))));
    for key in 0..KEYS {
        desk.keyed(key, sample(1, key, 10));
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
            sample: sample(2, 0, 500),
        },
    ];
    let keyed = vec![
        (0, sample(2, 0, 200)),
        (4, sample(1, 4, 11)),
        (1, sample(2, 1, 210)),
        (5, sample(1, 5, 11)),
        (2, sample(2, 2, 220)),
        (6, sample(1, 6, 11)),
        (3, sample(2, 3, 230)),
        (7, sample(1, 7, 11)),
        (0, sample(2, 0, 600)),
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
            if o >= 3 && map_before_seed && desk.rows[0].sample.is_some_and(|q| q.level == 500) {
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
/// item `Data(k * 1000 + level)` is key k's sample, into the latest map.
/// With `declare`, a generation opened for the same want as the one
/// before declares its key map unchanged (G5's renewal); `lie` is the
/// control that declares it and remaps anyway. An error `EXPIRED` is
/// classified `Now`, as a server's `token_expired`.
struct Chain {
    out: Out,
    /// The installed key map: the newest generation's.
    keys: Keys,
    /// The newest request's want.
    asked: u64,
    /// The want the installed key map was built for.
    keyed_for: Option<u64>,
    declare: bool,
    lie: bool,
}

/// Where the chain delivers: a window's ordered inbox and latest map, or
/// a tape of every delivery in the link's order (tests 7 and 8).
enum Out {
    Sinks {
        ordered: Sender<Ordered>,
        samples: LatestMapTx<u16, Sample>,
    },
    Tape(Arc<Mutex<Vec<Put>>>),
}

/// One delivery: to the ordered sink, or a key's value to the map.
#[derive(Clone, Copy, Debug)]
enum Put {
    Ordered(Ordered),
    Keyed(usize, Sample),
}

/// A `token_expired`-style error: classified `Now`.
const EXPIRED: Oops = Oops(401);

impl Chain {
    fn new(out: Out) -> Self {
        Self {
            out,
            keys: Keys::default(),
            asked: 0,
            keyed_for: None,
            declare: false,
            lie: false,
        }
    }

    fn put(&mut self, put: Put) {
        match (&mut self.out, put) {
            (Out::Sinks { ordered, .. }, Put::Ordered(ev)) => assert!(
                ordered.try_send_with(|slot| *slot = ev).is_ok(),
                "the test's inbox is large enough"
            ),
            (Out::Sinks { samples, .. }, Put::Keyed(key, sample)) => {
                let _ = samples.set(key as u16, sample);
            }
            (Out::Tape(tape), put) => tape.lock().expect("the tape").push(put),
        }
    }
}

impl Protocol<Wire> for Chain {
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Req {
        self.asked = *open.want;
        Req {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn received(&mut self, rx: Rx, item: &mut Msg) -> Delivery {
        let Msg::Data(v) = *item else {
            return Delivery::Delivered;
        };
        if rx.generation != self.keys.generation {
            let stable = self.declare
                && self.keyed_for == Some(self.asked)
                && rx.generation.0 == self.keys.generation.0 + 1;
            let map = if stable && !self.lie {
                self.keys.map
            } else {
                keys_of(rx.generation).map
            };
            self.keys = Keys {
                generation: rx.generation,
                map,
                stable,
            };
            self.keyed_for = Some(self.asked);
            self.put(Put::Ordered(Ordered::Keys(self.keys)));
        }
        let key = (v / 1000) as usize;
        let sample = Sample {
            generation: rx.generation,
            sym: self.keys.map[key],
            level: (v % 1000) as u32,
        };
        self.put(Put::Keyed(key, sample));
        Delivery::Delivered
    }

    fn state(&mut self, state: State) -> Delivery {
        self.put(Put::Ordered(Ordered::State(state)));
        Delivery::Delivered
    }

    fn poll_space(&mut self, _sink: SinkId, _cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        Poll::Ready(Ok(()))
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        Delivery::Delivered
    }

    fn classify(&mut self, end: End<'_, Oops>, _cx: &mut ClassifyCx) -> Retry {
        match end {
            End::Failed(&EXPIRED) => Retry::Now,
            _ => Retry::Backoff,
        }
    }
}

/// Which sink an apply came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Sink {
    Ordered,
    Map,
}

/// The window's state: the desk, and the sinks' applies in order, each
/// with its generation.
struct Board {
    desk: Desk,
    applies: Vec<(Sink, Gen)>,
}

/// An ordered event's generation (a filler's is 0).
fn generation_of(ev: Ordered) -> Gen {
    match ev {
        Ordered::None => Gen(0),
        Ordered::State(state) => state.generation(),
        Ordered::Keys(keys) => keys.generation,
        Ordered::Seed { sample, .. } => sample.generation,
    }
}

fn apply_ordered(board: &mut Board, _marks: &mut Marks, ev: &mut Ordered) {
    board.applies.push((Sink::Ordered, generation_of(*ev)));
    board.desk.ordered(*ev);
}

fn apply_sample(board: &mut Board, _marks: &mut Marks, key: u16, sample: Sample) {
    board.applies.push((Sink::Map, sample.generation));
    board.desk.keyed(usize::from(key), sample);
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
    let (map, samples) = LatestMap::new(&changes, KEYS, Sample::default());
    let (latest, latest_tx) = harness.latest(State::START);
    let board = harness.edit(|lease| {
        let st = lease.insert_state(|_| Board {
            desk: Desk::new(Rules::Sound),
            applies: Vec::new(),
        });
        lease.own_inbox(inbox, st, apply_ordered);
        lease.own_latest_map(map, st, apply_sample);
        st
    });
    let rt = paused_runtime();
    let scope = Scope::new(rt.handle());
    let wire = Wire::new();
    let first = wire.open();
    let second = wire.open();
    let chain = Chain::new(Out::Sinks {
        ordered: Sender::new(ordered_tx),
        samples,
    });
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
            assert_eq!(shown.map(|q| q.level), Some(200 + key as u32), "key {key}");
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
            if let Some(&(first, _)) = applies.first() {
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
                    && row.sample.is_some_and(|q| {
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

/// Runs the link's runtime for `d` of paused time, then lets its task take
/// what that time brought.
fn run(rt: &tokio::runtime::Runtime, d: Duration) {
    rt.block_on(async {
        tokio::time::sleep(d).await;
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
    });
}

/// Test 2's switch: how a want reopens, whether the new generation's keys
/// are declared unchanged, the ingest budget, and the drain order.
#[derive(Clone, Copy, Debug)]
struct Blink {
    make_before_break: bool,
    stable: bool,
    budget: usize,
    /// A filler pushed to the ordered inbox at this millisecond: a frame
    /// with both sinks due turns the ingest's order, which sink the
    /// switch's frame takes first.
    filler: Option<u64>,
}

/// What test 2 counted.
#[derive(Clone, Copy, Debug)]
struct Blinked {
    /// The sink that brought generation 2 to the desk first: its key map
    /// and `Live` (the ordered sink) or its values (the map).
    first: Sink,
    /// Frames from the want on with a row blank, and blank rows summed
    /// over those frames.
    frames: u32,
    rows: u32,
}

/// Key `(t / 2) % 8`'s value at tick `t`.
fn tick(t: u64) -> u64 {
    (t / 2 % KEYS as u64) * 1000 + 1 + t / 2 % 999
}

/// Test 2's run, one millisecond at a time, a frame every 8: the old
/// stream ticks a key every 2 ms, so every row has a value before the
/// want at 40 ms; the new server sends its first value 20 ms after the
/// want (the open), then ticks every key within 16 ms. Every row is
/// present before and after the switch.
fn blink(case: Blink) -> Blinked {
    let config = Config {
        ingest: Budget::events(case.budget),
        ..Config::default()
    };
    let mut harness = Harness::with_config(Env::PANEL, config, ());
    let changes = harness.core().changes().clone();
    let (inbox, ordered_tx) = Inbox::new(&changes, 64, Never);
    let filler = ordered_tx.clone();
    let (map, samples) = LatestMap::new(&changes, KEYS, Sample::default());
    let board = harness.edit(|lease| {
        let st = lease.insert_state(|_| Board {
            desk: Desk::new(Rules::Sound),
            applies: Vec::new(),
        });
        lease.own_inbox(inbox, st, apply_ordered);
        lease.own_latest_map(map, st, apply_sample);
        st
    });
    let rt = paused_runtime();
    let scope = Scope::new(rt.handle());
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let mut chain = Chain::new(Out::Sinks {
        ordered: Sender::new(ordered_tx),
        samples,
    });
    chain.declare = true;
    let spec = spec()
        .make_before_break(case.make_before_break)
        .open_timeout(Some(Duration::from_secs(5)));
    let mut link = Link::open(&scope, wire.clone(), chain, 1, spec).expect("an open scope");
    let mut first = None;
    let (mut frames, mut rows) = (0, 0);
    for t in 0..120_u64 {
        if t % 2 == 0 {
            // Sent after the switch (or the break): never read.
            old.data([tick(t)]);
            if t >= 60 {
                new.data([tick(t - 60)]);
            }
        }
        if case.filler == Some(t) {
            assert!(filler.try_push(Ordered::None).is_ok(), "room");
        }
        if t == 40 {
            let want = if case.stable { 1 } else { 2 };
            link.set_want(want).expect("the link runs");
        }
        run(&rt, Duration::from_millis(1));
        if t % 8 != 7 {
            continue;
        }
        harness.step();
        let (desk, applies) = harness.edit(|lease| {
            lease
                .update(board, |board, _| {
                    (board.desk.clone(), std::mem::take(&mut board.applies))
                })
                .expect("the board")
        });
        if first.is_none() {
            first = applies
                .iter()
                .find(|&&(_, g)| g == Gen(2))
                .map(|&(sink, _)| sink);
        }
        assert!(
            desk.shows_only_its_own_keys(),
            "{case:?} at {t} ms: {desk:?}"
        );
        if t >= 40 {
            let blank = (0..KEYS).filter(|&key| desk.shown(key).is_none()).count() as u32;
            frames += u32::from(blank > 0);
            rows += blank;
        }
        if t == 119 {
            assert_eq!(desk.generation, Gen(2), "{case:?}");
            for key in 0..KEYS {
                let shown = desk.shown(key).map(|q| q.generation);
                assert_eq!(shown, Some(Gen(2)), "{case:?}: key {key} at the end");
            }
        }
    }
    assert!(old.dropped(), "{case:?}");
    Blinked {
        first: first.expect("a generation-2 apply"),
        frames,
        rows,
    }
}

/// MT-3 test 2: the blink, measured. Over a want change the old stream's
/// rows are blank until the new generation's value lands (R5): the count
/// of frames with a blank row, for a remapping switch and a declared
/// key-stable one, make-before-break and break-before-make, in both drain
/// orders, under the default ingest budget and a budget of 4 events a
/// frame (about one frame's ticks, so a switch frame is cut). A declared
/// key-stable switch draws the old rows stale, never blank, unless the
/// budget cuts the frame with the map first. The control: a remapping
/// switch blinks in every run, so the count sees a blink.
#[test]
fn the_blink_of_a_switch_is_counted() {
    let mut seen = Vec::new();
    for budget in [4096, 4] {
        for make_before_break in [true, false] {
            for stable in [false, true] {
                // A run per drain order: a filler moves the turning order,
                // but one that a frame cut by the budget defers turns it
                // twice, so fillers are tried until both orders ran.
                let mut orders: Vec<(Blink, Blinked)> = Vec::new();
                for filler in std::iter::once(None).chain((2..64).step_by(2).map(Some)) {
                    if orders.len() == 2 {
                        break;
                    }
                    let case = Blink {
                        make_before_break,
                        stable,
                        budget,
                        filler,
                    };
                    let blinked = blink(case);
                    if orders.iter().all(|(_, b)| b.first != blinked.first) {
                        println!("{case:?}: {blinked:?}");
                        orders.push((case, blinked));
                    }
                }
                assert_eq!(
                    orders.len(),
                    2,
                    "both drain orders: budget {budget}, make-before-break \
                     {make_before_break}, stable {stable}"
                );
                seen.extend(orders);
            }
        }
    }
    for (case, blinked) in seen {
        assert!(blinked.rows >= blinked.frames, "{case:?}");
        if !case.stable {
            assert!(blinked.frames > 0, "control: a remap blinks: {case:?}");
        } else if case.budget == 4096 || blinked.first == Sink::Ordered {
            assert_eq!(blinked.frames, 0, "stale ink, not blank: {case:?}");
        }
    }
}

/// A link through a chain that records every delivery: tests 7 and 8.
struct Taped {
    link: Link<u64>,
    tape: Arc<Mutex<Vec<Put>>>,
    _scope: Scope,
    rt: tokio::runtime::Runtime,
}

impl Taped {
    fn open(wire: &Wire, declare: bool, lie: bool) -> Self {
        let rt = paused_runtime();
        let scope = Scope::new(rt.handle());
        let tape = Arc::new(Mutex::new(Vec::new()));
        let mut chain = Chain::new(Out::Tape(tape.clone()));
        chain.declare = declare;
        chain.lie = lie;
        let spec = spec()
            .make_before_break(true)
            .open_timeout(Some(Duration::from_secs(5)));
        let link = Link::open(&scope, wire.clone(), chain, 1, spec).expect("an open scope");
        Self {
            link,
            tape,
            _scope: scope,
            rt,
        }
    }

    fn run(&self, d: Duration) {
        run(&self.rt, d);
    }

    fn settle(&self) {
        self.run(Duration::ZERO);
    }

    /// The time until the wire's `n`th connect, in 1 ms steps.
    fn until_connect(&self, wire: &Wire, n: usize) -> Duration {
        let mut waited = Duration::ZERO;
        while wire.connects() < n {
            assert!(waited < Duration::from_secs(10), "no connect {n}");
            self.run(Duration::from_millis(1));
            waited += Duration::from_millis(1);
        }
        waited
    }

    fn tape(&self) -> Vec<Put> {
        self.tape.lock().expect("the tape").clone()
    }
}

/// A tape's two sinks, leaving out the states that change only the
/// desk's phase (no check reads it), so the interleavings stay few.
fn sinks(tape: &[Put]) -> (Vec<Ordered>, Vec<(usize, Sample)>) {
    let (mut ordered, mut keyed) = (Vec::new(), Vec::new());
    let mut generation = Gen(0);
    for &put in tape {
        match put {
            Put::Ordered(Ordered::State(state))
                if !state.is_live() && state.generation() <= generation => {}
            Put::Ordered(ev) => {
                generation = generation.max(generation_of(ev));
                ordered.push(ev);
            }
            Put::Keyed(key, sample) => keyed.push((key, sample)),
        }
    }
    (ordered, keyed)
}

/// R1: per sink, nothing of a generation after something of a later one.
fn in_writer_order(tape: &[Put]) -> bool {
    let (mut ordered, mut keyed) = (Gen(0), Gen(0));
    tape.iter().all(|&put| {
        let (last, generation) = match put {
            Put::Ordered(Ordered::None) => return true,
            Put::Ordered(ev) => (&mut ordered, generation_of(ev)),
            Put::Keyed(_, sample) => (&mut keyed, sample.generation),
        };
        let kept = generation >= *last;
        *last = generation.max(*last);
        kept
    })
}

/// What each row shows once a whole tape is applied: its newest
/// generation's last value, when the final key map holds that generation.
fn final_rows(ordered: &[Ordered], keyed: &[(usize, Sample)]) -> [Option<Sample>; KEYS] {
    let keys = ordered
        .iter()
        .rev()
        .find_map(|ev| match *ev {
            Ordered::Keys(keys) => Some(keys),
            _ => None,
        })
        .expect("a key map");
    let mut rows = [None::<Sample>; KEYS];
    for &(key, sample) in keyed {
        if rows[key].is_none_or(|row| sample.generation >= row.generation) {
            rows[key] = Some(sample);
        }
    }
    rows.map(|row| row.filter(|q| keys.holds(q.generation)))
}

fn binomial(n: u64, k: u64) -> u64 {
    (0..k).fold(1, |c, i| c * (n - i) / (i + 1))
}

/// Replays a tape's two sinks in every interleaving that keeps each
/// sink's order, checking the desk after every single apply. A run of map
/// values between two ordered applies is applied a value at a time or,
/// with `coalesce`, as one latest-wins drain (the map keeps each key's
/// last value). Returns the interleavings run and the checks that failed:
/// "fence", a value shown under a key map that does not hold its
/// generation or symbol (R0, R5, R6); "last", once the whole tape is
/// applied, a row not showing its newest generation's last value.
fn replay(tape: &[Put], rules: Rules, coalesce: bool) -> (u64, BTreeSet<&'static str>) {
    let (ordered, keyed) = sinks(tape);
    let total = ordered.len() + keyed.len();
    assert!(!ordered.is_empty() && total < 64);
    let rows = final_rows(&ordered, &keyed);
    let mut failed = BTreeSet::new();
    let mut runs = 0;
    let mut mask: u64 = (1 << ordered.len()) - 1;
    while mask < 1 << total {
        runs += 1;
        let mut desk = Desk::new(rules);
        let mut check = |desk: &Desk| {
            if !desk.shows_only_its_own_keys() {
                failed.insert("fence");
            }
        };
        let (mut o, mut m, mut at) = (0, 0, 0);
        while at < total {
            if mask & (1 << at) != 0 {
                desk.ordered(ordered[o]);
                check(&desk);
                o += 1;
                at += 1;
                continue;
            }
            let mut end = at;
            while end < total && mask & (1 << end) == 0 {
                end += 1;
            }
            let values = &keyed[m..m + end - at];
            m += end - at;
            at = end;
            if coalesce {
                let mut last = [None; KEYS];
                for &(key, sample) in values {
                    last[key] = Some(sample);
                }
                for (key, sample) in last.into_iter().enumerate() {
                    if let Some(sample) = sample {
                        desk.keyed(key, sample);
                        check(&desk);
                    }
                }
            } else {
                for &(key, sample) in values {
                    desk.keyed(key, sample);
                    check(&desk);
                }
            }
        }
        if (0..KEYS).any(|key| desk.shown(key) != rows[key]) {
            failed.insert("last");
        }
        // The next mask with as many ordered applies (Gosper's hack).
        let low = mask & mask.wrapping_neg();
        let carried = mask + low;
        mask = (((carried ^ mask) >> 2) / low) | carried;
    }
    assert_eq!(runs, binomial(total as u64, ordered.len() as u64));
    (runs, failed)
}

/// Test 7's switch: generation 1 on keys 0-7; a want that remaps; three
/// old values read during the switch; the new stream's open and three
/// more values; an old value sent after the switch, never read.
fn remap_tape() -> Vec<Put> {
    let wire = Wire::new();
    let old = wire.open();
    let new = wire.open();
    let mut taped = Taped::open(&wire, false, false);
    taped.settle();
    old.data((0..KEYS as u64).map(|key| key * 1000 + 10));
    taped.settle();
    taped.link.set_want(2).expect("the link runs");
    taped.settle();
    assert_eq!(wire.connects(), 2, "the new stream connects");
    old.data([1011, 4011, 6011]);
    taped.settle();
    new.data([200, 4204]);
    taped.settle();
    old.data([5012]);
    new.data([1201, 2202]);
    taped.settle();
    assert!(old.dropped());
    assert_eq!(old.unread(), 1, "the old value sent after the switch");
    taped.tape()
}

/// MT-3 test 7: the fence across a remap. A real make-before-break switch
/// to a want that remaps every key, its two sinks replayed in every
/// interleaving, a value at a time and as latest-wins drains: after every
/// single apply no value shows under a key map not its generation's (R0,
/// R5, R6), and each row ends on its newest value. On the sound desk the
/// fence holds for any tape in any order; what holds the link to R1 is the
/// tape's writer order, its shape by generation, and the old stream
/// dropped at the switch with its later value unread. The controls check
/// the checker: a tape with an old value after the new generation's breaks
/// R1 and, drained with it, leaves the row on the old value; R5 without
/// the key map's generation shows a value under the wrong map.
#[test]
fn the_fence_holds_across_a_remapping_switch() {
    let tape = remap_tape();
    assert!(in_writer_order(&tape), "R1: {tape:?}");
    let (ordered, keyed) = sinks(&tape);
    let generations: Vec<u32> = keyed.iter().map(|(_, q)| q.generation.0).collect();
    assert_eq!(generations, [[1_u32; 11].as_slice(), &[2; 4]].concat());
    let maps: Vec<(u32, bool)> = ordered
        .iter()
        .filter_map(|ev| match *ev {
            Ordered::Keys(keys) => Some((keys.generation.0, keys.stable)),
            _ => None,
        })
        .collect();
    assert_eq!(maps, [(1, false), (2, false)]);
    for coalesce in [false, true] {
        let (runs, failed) = replay(&tape, Rules::Sound, coalesce);
        println!("coalesce {coalesce}: {runs} interleavings");
        assert_eq!(failed, BTreeSet::new(), "coalesce {coalesce}");
    }

    // An old value delivered after the new generation's first.
    let mut planted = tape.clone();
    let at = planted
        .iter()
        .position(|put| matches!(put, Put::Keyed(_, q) if q.generation == Gen(2)))
        .expect("a new value");
    let Put::Keyed(key, _) = planted[at] else {
        unreachable!()
    };
    planted.insert(at + 1, Put::Keyed(key, sample(1, key, 99)));
    assert!(!in_writer_order(&planted), "control: R1");
    let (_, failed) = replay(&planted, Rules::Sound, true);
    assert!(failed.contains("last"), "control: {failed:?}");
    // R5 without the key map's generation.
    let (_, failed) = replay(&tape, Rules::NoKeysGen, false);
    assert!(failed.contains("fence"), "control: {failed:?}");
}

/// Test 8's renewals. An equal want switches make-before-break; then a
/// `token_expired`-style end, twice in a row, then once more after a
/// healthy run. Returns the tape and the wait before each of the three
/// reopens.
fn renewal_tape(lie: bool) -> (Vec<Put>, [Duration; 3]) {
    let wire = Wire::new();
    let pipes: Vec<_> = (0..5).map(|_| wire.open()).collect();
    let mut taped = Taped::open(&wire, true, lie);
    taped.settle();
    pipes[0].data([10, 1011]);
    taped.settle();
    taped.run(Duration::from_secs(10));
    // The renewal: an equal want.
    taped.link.set_want(1).expect("the link runs");
    taped.settle();
    assert_eq!(wire.connects(), 2);
    pipes[0].data([3013]);
    taped.settle();
    assert!(!pipes[0].dropped(), "the old stream is read until the open");
    pipes[1].data([20, 1021]);
    taped.settle();
    assert!(pipes[0].dropped(), "and dropped at it");
    taped.run(Duration::from_secs(10));
    // The first expiry: at attempt 0, `Now` as given.
    pipes[1].fail(EXPIRED);
    taped.settle();
    let first = taped.until_connect(&wire, 3);
    pipes[2].data([30]);
    taped.settle();
    taped.run(Duration::from_secs(1));
    // The second, before a healthy run: the attempt's draw.
    pipes[2].fail(EXPIRED);
    taped.settle();
    let second = taped.until_connect(&wire, 4);
    pipes[3].data([2040]);
    taped.settle();
    // After `reset_after` of Live the attempt is 0 again.
    taped.run(Duration::from_secs(61));
    pipes[3].fail(EXPIRED);
    taped.settle();
    let third = taped.until_connect(&wire, 5);
    pipes[4].data([50]);
    taped.settle();
    (taped.tape(), [first, second, third])
}

/// MT-3 test 8: renewal by reopen (G5). An equal want reopens
/// make-before-break, its generation declared key-stable; a
/// `token_expired`-style end classified `Now` reopens at once the first
/// time and after the backoff draw the second (the control: after a
/// healthy run, at once again); the fence holds across all of them in
/// every interleaving, the old generation's rows drawn stale. The control:
/// a chain that declares key-stable and remaps shows a value under the
/// wrong key map.
#[test]
fn a_renewal_keeps_the_fence() {
    let (tape, waits) = renewal_tape(false);
    println!("reopen waits: {waits:?}");
    assert_eq!(waits[0], Duration::ZERO, "the first expiry reopens at once");
    assert!(
        waits[1] > Duration::ZERO && waits[1] <= Duration::from_secs(4),
        "the second waits a backoff draw: {waits:?}"
    );
    assert_eq!(waits[2], Duration::ZERO, "control: after a healthy run");
    assert!(in_writer_order(&tape), "R1: {tape:?}");
    let (ordered, keyed) = sinks(&tape);
    let maps: Vec<(u32, bool)> = ordered
        .iter()
        .filter_map(|ev| match *ev {
            Ordered::Keys(keys) => Some((keys.generation.0, keys.stable)),
            _ => None,
        })
        .collect();
    assert_eq!(
        maps,
        [(1, false), (2, true), (3, true), (4, true), (5, true)]
    );
    assert_eq!(keyed.len(), 8);
    let rows = final_rows(&ordered, &keyed);
    assert_eq!(
        rows.map(|row| row.map(|q| q.generation.0)),
        [Some(5), None, Some(4), None, None, None, None, None],
        "key 2 one generation behind, in stale ink; keys 1 and 3 blank"
    );
    for coalesce in [false, true] {
        let (runs, failed) = replay(&tape, Rules::Sound, coalesce);
        println!("coalesce {coalesce}: {runs} interleavings");
        assert_eq!(failed, BTreeSet::new(), "coalesce {coalesce}");
    }

    let (lied, _) = renewal_tape(true);
    let (_, failed) = replay(&lied, Rules::Sound, false);
    assert!(failed.contains("fence"), "control: {failed:?}");
}
