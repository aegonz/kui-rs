//! `Action`: an event's write to state, as data (design rule 4;
//! `s5-design.md` §3).
//!
//! A view that reacts to input holds an [`Action`] in its props instead of
//! a closure, so its props still compare: an action is a reducer `fn`, the
//! state it writes and a `Copy + PartialEq` message, and two are equal
//! when all three are. A shared payload belongs in the state the handle
//! names, not in the message. A lease fires one ([`Lease::fire`]); phase
//! code holds no lease, so no phase fires an action.

use std::fmt;

use super::{Lease, Marks, Phases, StateId};

/// A reducer of state `S` with message `M`, called with an argument `A`
/// when fired (the event's data: a pointer position, a key; `()` for none).
pub type Reducer<S, M, A> = fn(&mut ActionCx<'_>, StateId<S>, M, A);

/// An event's write to state `S`, as data: a reducer, the state and a
/// message. `Copy`, so it rides in props, and compared by all three
/// (see [`PartialEq`]).
///
/// ```
/// use kui_core::cells::Local;
/// use kui_core::phase::{Action, ActionCx, Config, Phases, StateId};
///
/// kui_core::state! { struct Counter { count: Local<u32> } }
///
/// fn add(cx: &mut ActionCx<'_>, st: StateId<Counter>, by: u32, (): ()) {
///     cx.update(st, |counter, marks| {
///         counter.count.edit(marks, |count| *count += by);
///     });
/// }
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let mut lease = phases.lease();
/// let st = lease.insert_state(|cx| Counter { count: cx.local(0) });
/// let plus_two = Action::new(st, 2, add);
/// lease.fire(&plus_two, ());
/// lease.fire(&plus_two, ());
/// assert_eq!(*lease.state(st).unwrap().count.get(&lease), 4);
/// assert_eq!(plus_two, Action::new(st, 2, add));
/// assert_ne!(plus_two, Action::new(st, 3, add));
/// ```
pub struct Action<S, M, A = ()> {
    reduce: Reducer<S, M, A>,
    state: StateId<S>,
    message: M,
}

impl<S, M, A> Action<S, M, A> {
    /// `reduce`, run on `state` with `message` when fired.
    pub const fn new(state: StateId<S>, message: M, reduce: Reducer<S, M, A>) -> Self {
        Self {
            reduce,
            state,
            message,
        }
    }

    /// The state it writes.
    pub const fn state(&self) -> StateId<S> {
        self.state
    }

    /// Its message.
    pub const fn message(&self) -> &M {
        &self.message
    }
}

impl<S, M: Copy, A> Clone for Action<S, M, A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M: Copy, A> Copy for Action<S, M, A> {}

impl<S, M: PartialEq, A> PartialEq for Action<S, M, A> {
    /// The same reducer (by address), state and message. Two reducers the
    /// linker merged have identical bodies, so they are equal; the same
    /// reducer at two addresses only costs a rebind.
    fn eq(&self, other: &Self) -> bool {
        std::ptr::fn_addr_eq(self.reduce, other.reduce)
            && self.state == other.state
            && self.message == other.message
    }
}

impl<S, M: Eq, A> Eq for Action<S, M, A> {}

impl<S, M: fmt::Debug, A> fmt::Debug for Action<S, M, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Action")
            .field("reduce", &(self.reduce as *const ()))
            .field("state", &self.state)
            .field("message", &self.message)
            .finish()
    }
}

/// What a reducer writes through: the window's states. Opaque, so a later
/// stage can add dispatch and focus to it without changing any reducer.
pub struct ActionCx<'a> {
    phases: &'a mut Phases,
}

impl ActionCx<'_> {
    /// Write state `id`, any state, as [`Lease::update`] does: its cells'
    /// edits mark their readers for the next frame. `None` when the state
    /// was removed.
    pub fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R> {
        let phases = &mut *self.phases;
        let state = phases.states.get_mut(id)?;
        Some(write(state, &mut phases.marks))
    }
}

impl Lease<'_> {
    /// Run `action`'s reducer on its state with its message and `arg`.
    /// Its writes are a lease's: they show in the next frame.
    pub fn fire<S, M: Copy, A>(&mut self, action: &Action<S, M, A>, arg: A) {
        let mut cx = ActionCx {
            phases: &mut *self.phases,
        };
        (action.reduce)(&mut cx, action.state, action.message, arg);
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use crate::cells::Local;
    use crate::phase::Config;

    crate::state! {
        struct Count {
            n: Local<u64>,
        }
    }

    crate::state! {
        struct Log {
            last: Local<u64>,
        }
    }

    /// Adds its message and the argument to the count, and logs the count
    /// in a second state, which the message names.
    fn add(cx: &mut ActionCx<'_>, st: StateId<Count>, (by, log): (u64, StateId<Log>), arg: u64) {
        let n = cx
            .update(st, |count, marks| {
                count.n.edit(marks, |n| {
                    *n += by + arg;
                    *n
                })
            })
            .expect("the count");
        cx.update(log, |log, marks| log.last.set(marks, n));
    }

    fn other(_: &mut ActionCx<'_>, _: StateId<Count>, _: (u64, StateId<Log>), _: u64) {}

    #[test]
    fn firing_runs_the_reducer_on_its_states() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Count { n: cx.local(0) });
        let log = lease.insert_state(|cx| Log { last: cx.local(0) });
        let action = Action::new(st, (2, log), add);
        lease.fire(&action, 10);
        lease.fire(&action, 0);
        assert_eq!(*lease.state(st).unwrap().n.get(&lease), 14);
        assert_eq!(*lease.state(log).unwrap().last.get(&lease), 14);
        assert_eq!((action.state(), action.message().0), (st, 2));
        // A removed state is a write that does not happen.
        assert!(lease.remove_state(log));
        lease.fire(&action, 1);
        assert_eq!(*lease.state(st).unwrap().n.get(&lease), 17);
    }

    #[test]
    fn actions_are_equal_by_reducer_state_and_message() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Count { n: cx.local(0) });
        let st2 = lease.insert_state(|cx| Count { n: cx.local(0) });
        let log = lease.insert_state(|cx| Log { last: cx.local(0) });
        let action = Action::new(st, (1, log), add);
        let copy = action;
        assert_eq!(action, copy);
        assert_eq!(action, Action::new(st, (1, log), add));
        assert_ne!(action, Action::new(st, (2, log), add), "the message");
        assert_ne!(action, Action::new(st2, (1, log), add), "the state");
        assert_ne!(action, Action::new(st, (1, log), other), "the reducer");
        let shown = format!("{action:?}");
        assert!(shown.starts_with("Action { reduce: 0x"), "{shown}");
    }
}
