//! An exact month × category rollup for a stacked bar chart, kept in step
//! one edit at a time: an example of the data side of a chart.
//!
//! kui-chart draws [`Cats`]; the app sums them. Each transaction adds its
//! amount to its month's bucket for its category. Moving one to another
//! category ([`recategorize`]) moves its amount from the old bucket to the
//! new in the same write, and pushes an undo edit that moves it back, so
//! Undo keeps the chart in step. Amounts are exact minor units, and a
//! bucket is their exact sum: the rollup after any edits equals a fresh one
//! over the same transactions.

use kui_chart::{CatLabel, Cats};
use kui_core::cells::Local;
use kui_core::phase::{Lease, Marks, StateId};
use kui_core::undo::{Outcome, UndoEdit};
use kui_types::MenuText;

/// One transaction: its month (an index into the rollup's months), its
/// category, and its amount in minor units.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Tx {
    /// Its month, an index into the rollup's months.
    pub month: u8,
    /// Its category, an index into the rollup's categories.
    pub cat: u8,
    /// Its amount in minor units (cents).
    pub minor: i64,
}

kui_core::state! {
    /// The transactions and their rollup, month by category.
    pub struct Books {
        /// Every transaction.
        pub txs: Local<Vec<Tx>>,
        /// Their sums, month by category, at scale 2.
        pub by_month: Local<Cats>,
    }
}

/// The rollup of `txs` from scratch, `months` by `cats`, at `scale`.
#[must_use]
pub fn fresh(txs: &[Tx], months: &[CatLabel], cats: &[CatLabel], scale: u8) -> Cats {
    let mut minor = vec![0_i64; months.len() * cats.len()];
    for tx in txs {
        let at = usize::from(tx.month) * cats.len() + usize::from(tx.cat);
        if let Some(sum) = minor.get_mut(at) {
            *sum += tx.minor;
        }
    }
    let mut out = Cats::with_capacity(months.len(), cats.len());
    out.set_from(months, cats, &minor, scale);
    out
}

/// Moves transaction `tx` to category `to`, and its amount with it.
/// Returns the category it left, or `None` for no such transaction.
fn move_tx(books: &mut Books, marks: &mut Marks, tx: usize, to: u8) -> Option<u8> {
    let t = *books.txs.current().get(tx)?;
    if t.cat == to {
        return Some(to);
    }
    books.txs.edit(marks, |txs| txs[tx].cat = to);
    let month = usize::from(t.month);
    books.by_month.edit_if(marks, |c| {
        let from = c.minor(month, usize::from(t.cat)).unwrap_or(0) - t.minor;
        let into = c.minor(month, usize::from(to)).unwrap_or(0) + t.minor;
        let a = c.set_one(month, usize::from(t.cat), from);
        let b = c.set_one(month, usize::from(to), into);
        ((), a || b)
    });
    Some(t.cat)
}

/// Moves transaction `tx` to category `to` and pushes the edit that moves
/// it back.
pub fn recategorize(lease: &mut Lease<'_>, books: StateId<Books>, tx: usize, to: u8) {
    let Some(Some(from)) = lease.update(books, |b, marks| move_tx(b, marks, tx, to)) else {
        return;
    };
    if from != to {
        lease.undo_push(Recategorize {
            books,
            tx,
            from,
            to,
        });
    }
}

/// [`recategorize`]'s undo edit.
struct Recategorize {
    books: StateId<Books>,
    tx: usize,
    from: u8,
    to: u8,
}

impl Recategorize {
    fn apply(&self, lease: &mut Lease<'_>, to: u8) -> Outcome {
        let tx = self.tx;
        match lease.update(self.books, |b, marks| move_tx(b, marks, tx, to)) {
            Some(Some(_)) => Outcome::Done,
            _ => Outcome::Gone,
        }
    }
}

impl UndoEdit for Recategorize {
    fn name(&self) -> MenuText {
        MenuText::from_static("Categorize")
    }

    fn undo(&mut self, lease: &mut Lease<'_>) -> Outcome {
        self.apply(lease, self.from)
    }

    fn redo(&mut self, lease: &mut Lease<'_>) -> Outcome {
        self.apply(lease, self.to)
    }
}

/// A small deterministic random walk (xorshift), for the example's
/// transactions and edits.
pub struct Walk(pub u64);

impl Walk {
    /// The next number below `below` (at least 1).
    pub fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % below.max(1) as u64) as usize
    }
}

/// `count` transactions over `months` months and `cats` categories, each
/// between -$500 and $1,500, from `seed`.
#[must_use]
pub fn sample(count: usize, months: usize, cats: usize, seed: u64) -> Vec<Tx> {
    let mut walk = Walk(seed);
    (0..count)
        .map(|_| Tx {
            month: walk.next(months) as u8,
            cat: walk.next(cats) as u8,
            minor: walk.next(200_000) as i64 - 50_000,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui_chart::Month;
    use kui_core::phase::{Config, Phases};
    use kui_types::Command;

    /// Test 7: the rollup moved by 1,000 recategorizations equals a fresh
    /// one over the same transactions after each; undoing them one by one,
    /// and redoing them, keeps it equal too.
    #[test]
    fn the_rollup_kept_in_step_equals_a_fresh_one() {
        let months: Vec<CatLabel> = (1..=12)
            .map(|m| CatLabel::Month(Month::new(2026, m).expect("a month")))
            .collect();
        let cats: Vec<CatLabel> = ["Food", "Rent", "Travel", "Other"]
            .iter()
            .map(|n| CatLabel::text(n))
            .collect();
        let txs = sample(400, 12, 4, 0x9e37_79b9_7f4a_7c15);
        let mut phases = Phases::new(Config::default(), || {}, ());
        let books = phases.lease().insert_state(|cx| Books {
            by_month: cx.local(fresh(&txs, &months, &cats, 2)),
            txs: cx.local(txs),
        });
        let check = |phases: &mut Phases, what: &str| {
            let lease = phases.lease();
            let b = lease.state(books).expect("the books");
            let want = fresh(b.txs.get(&lease), &months, &cats, 2);
            assert_eq!(*b.by_month.get(&lease), want, "{what}");
        };
        let mut walk = Walk(7);
        for i in 0..1_000 {
            let (tx, to) = (walk.next(400), walk.next(4) as u8);
            recategorize(&mut phases.lease(), books, tx, to);
            check(&mut phases, &format!("after edit {i}"));
        }
        let mut undone = 0;
        while phases.app_undo(Command::Undo) {
            undone += 1;
            check(&mut phases, &format!("after undo {undone}"));
        }
        assert!(undone > 0, "the edits are undoable");
        while phases.app_undo(Command::Redo) {
            check(&mut phases, "after a redo");
        }
    }
}
