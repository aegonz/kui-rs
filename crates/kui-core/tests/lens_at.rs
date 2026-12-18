//! Element lenses: [`LensAt`] and [`LensAtMut`] (one element of an array of
//! cells), `state!`'s `#[cells(name)]` lens, [`Rd::field_at`],
//! [`Local::current`] and [`Lens::whole`].
//!
//! `macro_lenses_equal_themselves_across_two_modules` also runs in optimised
//! builds: the bench profile's (`cargo test --profile bench -p kui-core
//! --test lens_at`: opt-level 3, 16 codegen units, thin LTO), which the merge
//! floor runs as its `lens-at-bench` step, and the release profile's
//! (`--release`). An optimised build copies a small `fn` into each codegen
//! unit that takes its address, which is what the lens `fn`s'
//! `#[inline(never)]` stops; the bench profile is the one that splits the
//! two modules into two units, and fails without it. Its control, a small
//! `fn` with no `#[inline(never)]` reached in both modules as a lens `fn`
//! is (through a small lens-making helper), says whether an optimised build
//! did: one lens prints an `INCONCLUSIVE: ` line. A debug build (one
//! address in the floor's debug build, measured) proves nothing of it and
//! says nothing, so the floor's debug test steps count no inconclusive run
//! for it.

use std::io::Write as _;

use kui_core::cells::Local;
use kui_core::layout::Size;
use kui_core::phase::{
    Body, Config, Lens, LensAt, LensAtMut, MEASURE, MeasureCx, Phases, Rd, StateId, lane,
};
use kui_records::FrameDelta;

kui_core::state! {
    /// Three toggles, a few rows, and a count.
    pub struct Desk {
        /// Each toggle's chosen index.
        #[cells(index_at)]
        pub index: [Local<u8>; 3],
        #[cells(rows_at, mut rows_at_mut)]
        #[allow(dead_code, reason = "a second attribute after the mark")]
        pub rows: Box<[Local<u32>]>,
        pub count: Local<u32>,
    }
}

// The write lens's tests name the state and its maker by these names.
use self::{Desk as Board, desk as board};

/// A hand-written element `fn`: an item, never inlined, as `LensAt`
/// requires.
#[inline(never)]
fn row(desk: &Desk, at: u32) -> &Local<u32> {
    &desk.rows[at as usize]
}

#[inline(never)]
fn row_mut(desk: &mut Desk, at: u32) -> &mut Local<u32> {
    &mut desk.rows[at as usize]
}

#[inline(never)]
fn first_row(desk: &Desk, _at: u32) -> &Local<u32> {
    &desk.rows[0]
}

/// The cross-module test's control: a small element `fn` with no
/// `#[inline(never)]`, which a build that splits `left` and `right` into
/// two codegen units copies into each.
fn plain_row(desk: &Desk, at: u32) -> &Local<u32> {
    &desk.rows[at as usize]
}

/// The control's lens, made by a small helper as `state!`'s `rows_at` makes
/// the subject's, so the control's `fn` reaches each module the way the
/// subject's does.
fn plain_at(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u32>> {
    LensAt::new(st, plain_row, at)
}

fn desk(phases: &mut Phases) -> StateId<Desk> {
    phases.lease().insert_state(|cx| Desk {
        index: [cx.local(0), cx.local(1), cx.local(2)],
        rows: (0..4).map(|i| cx.local(i * 10)).collect(),
        count: cx.local(7),
    })
}

/// Equal when the handle, the `fn` and the index are, and unequal when
/// any one of the three differs.
#[test]
fn lens_at_equality_compares_each_part() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (st, other) = (desk(&mut phases), desk(&mut phases));
    let lens = LensAt::new(st, row, 1);
    assert_eq!(lens, LensAt::new(st, row, 1));
    assert_eq!(Desk::rows_at(st, 1), Desk::rows_at(st, 0).with_at(1));
    assert_ne!(lens, Desk::rows_at(st, 1), "the macro's fn is not `row`");
    assert_ne!(lens, LensAt::new(other, row, 1), "another state");
    assert_ne!(lens, LensAt::new(st, first_row, 1), "another fn");
    assert_ne!(lens, LensAt::new(st, row, 2), "another index");
    assert_ne!(lens, lens.with_at(2));
    assert_eq!((lens.state(), lens.at()), (st, 1));
    assert_eq!(Desk::index_at(st, 2), Desk::index_at(st, 2));
    assert_ne!(Desk::index_at(st, 2), Desk::index_at(st, 1));
    assert!(format!("{lens:?}").starts_with("LensAt {"));
    let lease = phases.lease();
    let state = lease.state(st).expect("inserted");
    assert_eq!(*lens.get(state).get(&lease), 10);
    assert_eq!(*Desk::rows_at(st, 3).get(state).get(&lease), 30);
    assert_eq!(*Desk::index_at(st, 2).get(state).get(&lease), 2);
}

/// A `LensAt` is its handle, its `fn` and its index: `Copy`, and at most
/// 24 bytes in a release build (a debug handle carries a tag).
#[test]
fn a_lens_at_is_a_handle_a_fn_and_an_index() {
    const fn copy<T: Copy>() {}
    copy::<LensAt<Desk, Local<u32>>>();
    copy::<LensAtMut<Desk, Local<u32>>>();
    type Parts = (StateId<Desk>, fn(&Desk, u32) -> &Local<u32>, u32);
    assert_eq!(size_of::<LensAt<Desk, Local<u32>>>(), size_of::<Parts>());
    #[cfg(not(debug_assertions))]
    assert!(size_of::<LensAt<Desk, Local<u32>>>() <= 24);
}

/// A `LensAtMut`'s read half is the plain `LensAt`; its `get_mut` writes
/// the element it names, and only that one.
#[test]
fn lens_at_mut_reads_as_the_plain_lens_and_writes_its_element() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = desk(&mut phases);
    let lens = LensAtMut::new(st, row, row_mut, 2);
    assert_eq!(lens.read(), LensAt::new(st, row, 2));
    assert_eq!(lens, LensAtMut::new(st, row, row_mut, 2));
    assert_ne!(lens, lens.with_at(1));
    assert_eq!((lens.state(), lens.at(), lens.with_at(1).at()), (st, 2, 1));
    let mut lease = phases.lease();
    lease.update(st, |desk, marks| lens.get_mut(desk).set(marks, 99));
    let state = lease.state(st).expect("inserted");
    let rows: Vec<u32> = state.rows.iter().map(|r| *r.get(&lease)).collect();
    assert_eq!(rows, [0, 10, 99, 30]);
    assert_eq!(*lens.get(state).get(&lease), 99);
}

/// The lens to write that `#[cells(rows_at, mut rows_at_mut)]` makes: its
/// read half is `rows_at`'s lens (one `get`), it is equal to itself and
/// unequal to another element's, and it writes its element alone.
#[test]
fn macro_lens_at_mut_shares_the_read_lens_and_writes_its_element() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = board(&mut phases);
    let lens = Board::rows_at_mut(st, 2);
    assert_eq!(lens.read(), Board::rows_at(st, 2), "one `get` for both");
    assert_eq!(lens, Board::rows_at_mut(st, 2));
    assert_ne!(lens, Board::rows_at_mut(st, 1));
    assert_eq!(lens.with_at(1), Board::rows_at_mut(st, 1));
    assert_ne!(lens, LensAtMut::new(st, row, row_mut, 2), "another `get`");
    assert_eq!(Board::rows_at(st, 2).with_mut(row_mut).read(), lens.read());
    let mut lease = phases.lease();
    lease.update(st, |state, marks| lens.get_mut(state).set(marks, 77));
    let state = lease.state(st).expect("inserted");
    let rows: Vec<u32> = state.rows.iter().map(|r| *r.get(&lease)).collect();
    assert_eq!(rows, [0, 10, 77, 30]);
    assert_eq!(*lens.get(state).get(&lease), 77);
}

/// The lenses one `state!` makes per marked field, and a hand-written
/// element `fn`, each taken in two modules: equal. In a build that copies
/// small `fn`s into each codegen unit, a lens `fn` without
/// `#[inline(never)]` gives two addresses here. The control, a lens of
/// `plain_row` made in both modules, gives two addresses only in such a
/// build; equal control lenses in an optimised build mean this run proved
/// nothing of it, and say so.
#[test]
fn macro_lenses_equal_themselves_across_two_modules() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let st = desk(&mut phases);
    if cfg!(not(debug_assertions)) && left::plain(st, 1) == right::plain(st, 1) {
        let _ = writeln!(
            std::io::stderr().lock(),
            "INCONCLUSIVE: lens_at's two modules share one codegen unit, or this build copies no \
             small fn into each (the control's `plain_row` lenses are equal): the lens fns' \
             identity across codegen units is not tested by this run"
        );
    }
    assert_eq!(left::index(st, 1), right::index(st, 1));
    assert_eq!(left::rows(st, 3), right::rows(st, 3));
    assert_eq!(left::rows_mut(st, 3), right::rows_mut(st, 3));
    assert_eq!(left::count(st), right::count(st));
    assert_eq!(left::hand(st, 2), right::hand(st, 2));
    assert_ne!(
        left::rows(st, 3),
        right::rows(st, 2),
        "the positive control"
    );
}

mod left {
    use super::{Board, Desk, LensAt, LensAtMut, Local, StateId, plain_at, row};
    use kui_core::phase::Lens;

    #[inline(never)]
    pub fn plain(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u32>> {
        plain_at(st, at)
    }

    #[inline(never)]
    pub fn index(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u8>> {
        Desk::index_at(st, at)
    }

    #[inline(never)]
    pub fn rows(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u32>> {
        Desk::rows_at(st, at)
    }

    #[inline(never)]
    pub fn rows_mut(st: StateId<Board>, at: u32) -> LensAtMut<Board, Local<u32>> {
        Board::rows_at_mut(st, at)
    }

    #[inline(never)]
    pub fn count(st: StateId<Desk>) -> Lens<Desk, Local<u32>> {
        Desk::count(st)
    }

    #[inline(never)]
    pub fn hand(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u32>> {
        LensAt::new(st, row, at)
    }
}

mod right {
    use super::{Board, Desk, LensAt, LensAtMut, Local, StateId, plain_at, row};
    use kui_core::phase::Lens;

    #[inline(never)]
    pub fn plain(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u32>> {
        plain_at(st, at)
    }

    #[inline(never)]
    pub fn index(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u8>> {
        Desk::index_at(st, at)
    }

    #[inline(never)]
    pub fn rows(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u32>> {
        Desk::rows_at(st, at)
    }

    #[inline(never)]
    pub fn rows_mut(st: StateId<Board>, at: u32) -> LensAtMut<Board, Local<u32>> {
        Board::rows_at_mut(st, at)
    }

    #[inline(never)]
    pub fn count(st: StateId<Desk>) -> Lens<Desk, Local<u32>> {
        Desk::count(st)
    }

    #[inline(never)]
    pub fn hand(st: StateId<Desk>, at: u32) -> LensAt<Desk, Local<u32>> {
        LensAt::new(st, row, at)
    }
}

/// A root whose Measure reaches row `at` through `rd.field_at`, and reads
/// its cell only when `read_cell`.
struct Reader {
    st: StateId<Desk>,
    at: u32,
    read_cell: bool,
}

impl Body for Reader {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        let cell = rd.field_at(Desk::rows_at(self.st, self.at));
        if self.read_cell {
            let _ = rd.local(cell);
        }
        let _ = rd.local(&rd.state(self.st).count);
        Size::new(10.0, 10.0)
    }
}

fn reader_window(read_cell: bool) -> (Phases, StateId<Desk>) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(100, 100, 1.0);
    let st = unrooted.lease().insert_state(|cx| Desk {
        index: [cx.local(0), cx.local(1), cx.local(2)],
        rows: (0..4).map(|i| cx.local(i * 10)).collect(),
        count: cx.local(7),
    });
    let mut phases = unrooted.root(Reader {
        st,
        at: 2,
        read_cell,
    });
    phases.frame(false, &mut FrameDelta::new());
    (phases, st)
}

/// Measure runs of the root in one frame after `write`.
fn measures_after(
    phases: &mut Phases,
    st: StateId<Desk>,
    write: impl FnOnce(&mut Desk, &mut kui_core::phase::Marks),
) -> u64 {
    phases.lease().update(st, write);
    let before = phases.visits();
    phases.frame(false, &mut FrameDelta::new());
    phases.visits().since(before).lane(MEASURE)
}

/// `rd.field_at` records no edge of its own: reaching an element reads
/// nothing, and only a read of its cell joins the reads, so only that
/// cell's writes re-run the reader.
#[test]
fn field_at_records_no_edge_of_its_own() {
    let srcs = |phases: &mut Phases, st: StateId<Desk>| {
        let lease = phases.lease();
        let desk = lease.state(st).expect("inserted");
        (desk.count.src(), desk.rows[2].src())
    };
    let (mut phases, st) = reader_window(false);
    let root = phases.root();
    let (count_src, _) = srcs(&mut phases, st);
    let reads: Vec<u32> = phases.reads(root, MEASURE).collect();
    assert_eq!(reads, [count_src], "reaching the row read nothing");
    assert_eq!(
        measures_after(&mut phases, st, |d, m| {
            d.rows[2].set(m, 5);
        }),
        0
    );

    let (mut phases, st) = reader_window(true);
    let root = phases.root();
    let (count_src, row_src) = srcs(&mut phases, st);
    let reads: Vec<u32> = phases.reads(root, MEASURE).collect();
    assert_eq!(reads, [row_src, count_src], "the cell's read is the edge");
    assert_eq!(
        measures_after(&mut phases, st, |d, m| {
            d.rows[2].set(m, 5);
        }),
        1
    );
    assert_eq!(
        measures_after(&mut phases, st, |d, m| {
            d.rows[1].set(m, 5);
        }),
        0,
        "another row's write"
    );
}

/// A writer reads its own cells with `Local::current`, which pushes no
/// mark: an update that only reads re-runs no reader, and the same update
/// that writes does (the control).
#[test]
fn local_current_pushes_no_mark() {
    let (mut phases, st) = reader_window(false);
    let mut seen = 0;
    assert_eq!(
        measures_after(&mut phases, st, |d, _| seen = *d.count.current()),
        0
    );
    assert_eq!(seen, 7);
    assert_eq!(
        measures_after(&mut phases, st, |d, m| {
            let next = *d.count.current() + 1;
            d.count.set(m, next);
        }),
        1
    );
    let lease = phases.lease();
    assert_eq!(*lease.state(st).expect("inserted").count.get(&lease), 8);
}

/// `Lens::whole` is the identity lens: it reaches the state itself, writes
/// through it, and two calls compare equal.
#[test]
fn the_whole_lens_reaches_the_state() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let (st, other) = (desk(&mut phases), desk(&mut phases));
    let whole = Lens::whole(st);
    assert_eq!(whole, Lens::whole(st));
    assert_ne!(whole, Lens::whole(other));
    assert_eq!(whole.state(), st);
    let mut lease = phases.lease();
    lease.update(st, |desk, marks| {
        let same: *const Desk = whole.get(desk);
        assert!(std::ptr::eq(same, desk));
        whole.get_mut(desk).count.set(marks, 42);
    });
    assert_eq!(*lease.state(st).expect("inserted").count.get(&lease), 42);
    assert_eq!(*lease.state(other).expect("inserted").count.get(&lease), 7);
}
