//! `Action`: an event's write to state, as data (design rule 4).
//!
//! A view that reacts to input holds an [`Action`] in its props instead of
//! a closure, so its props still compare: an action is a reducer `fn` in
//! one of three forms, the state it writes and a `Copy + PartialEq`
//! message, and two are equal when the form, the `fn`, the state and the
//! message are. A shared payload belongs
//! in the state the handle names, not in the message. A lease fires one
//! ([`Lease::fire`]); phase code holds no lease, so no phase fires an
//! action.

use std::fmt;
use std::ptr;
use std::time::Duration;

use kui_records::{PaletteEntry, PaletteRangeError};

use crate::anim::Curve;

use super::{Lease, Marks, StateId};
use crate::anim::MotionMode;
use crate::band::Band;

/// A reducer of state `S` with message `M`, called with an argument `A`
/// when fired (the event's data: a pointer position, a key; `()` for none).
pub type Reducer<S, M, A> = fn(&mut ActionCx<'_>, StateId<S>, M, A);

/// How an action writes: the full form, which reaches the window through
/// [`ActionCx`], or one of the two state-only forms.
enum Reduce<S, M, A> {
    /// [`Action::new`]'s reducer.
    Full(Reducer<S, M, A>),
    /// [`Action::on`]'s write, on the state alone.
    State(fn(&mut S, &mut Marks)),
    /// [`Action::with`]'s write, on the state with the message.
    StateMsg(fn(&mut S, &mut Marks, M)),
}

impl<S, M, A> Clone for Reduce<S, M, A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M, A> Copy for Reduce<S, M, A> {}

impl<S, M, A> Reduce<S, M, A> {
    /// The same form and the same `fn`, by address.
    fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Full(a), Self::Full(b)) => ptr::fn_addr_eq(a, b),
            (Self::State(a), Self::State(b)) => ptr::fn_addr_eq(a, b),
            (Self::StateMsg(a), Self::StateMsg(b)) => ptr::fn_addr_eq(a, b),
            _ => false,
        }
    }
}

impl<S, M, A> fmt::Debug for Reduce<S, M, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (form, at) = match *self {
            Self::Full(reduce) => ("Full", reduce as *const ()),
            Self::State(write) => ("State", write as *const ()),
            Self::StateMsg(write) => ("StateMsg", write as *const ()),
        };
        f.debug_tuple(form).field(&at).finish()
    }
}

/// An event's write to state `S`, as data: a reducer, the state and a
/// message. `Copy`, so it rides in props, and compared by all three
/// (see [`PartialEq`]).
///
/// Three forms, by what the write needs:
/// - [`Action::on`]: `fn(&mut S, &mut Marks)`, the state alone;
/// - [`Action::with`]: `fn(&mut S, &mut Marks, M)`, the state and the
///   message;
/// - [`Action::new`]: a [`Reducer`], with [`ActionCx`] (any state, the
///   palette, the window's lease: a copy, the focus), the handle, the
///   message and the event's argument.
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
    reduce: Reduce<S, M, A>,
    state: StateId<S>,
    message: M,
}

impl<S, M, A> Action<S, M, A> {
    /// `reduce`, run on `state` with `message` when fired.
    pub const fn new(state: StateId<S>, message: M, reduce: Reducer<S, M, A>) -> Self {
        Self {
            reduce: Reduce::Full(reduce),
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

impl<S: Send + 'static, A> Action<S, (), A> {
    /// `write`, run on `state` when fired. The event's argument is ignored,
    /// so one write `fn` fits any event, whatever its argument.
    /// A write that needs another state, the palette or the window (a copy,
    /// the focus) takes the full form ([`Action::new`]).
    ///
    /// ```
    /// use kui_core::cells::Local;
    /// use kui_core::phase::{Action, Config, Marks, Phases};
    ///
    /// kui_core::state! { struct Counter { count: Local<u32> } }
    ///
    /// fn bump(counter: &mut Counter, marks: &mut Marks) {
    ///     counter.count.edit(marks, |count| *count += 1);
    /// }
    ///
    /// let mut phases = Phases::new(Config::default(), || {}, ());
    /// let mut lease = phases.lease();
    /// let st = lease.insert_state(|cx| Counter { count: cx.local(0) });
    /// let click = Action::on(st, bump);
    /// lease.fire(&click, ());
    /// // Any argument: it is ignored.
    /// lease.fire(&Action::on(st, bump), 7_usize);
    /// assert_eq!(*lease.state(st).unwrap().count.get(&lease), 2);
    /// assert_eq!(click, Action::on(st, bump));
    /// ```
    pub const fn on(state: StateId<S>, write: fn(&mut S, &mut Marks)) -> Self {
        Self {
            reduce: Reduce::State(write),
            state,
            message: (),
        }
    }
}

impl<S: Send + 'static, M: Copy, A> Action<S, M, A> {
    /// `write`, run on `state` with `message` when fired; the event's
    /// argument is ignored, as [`Action::on`]'s is.
    ///
    /// ```
    /// use kui_core::cells::Local;
    /// use kui_core::phase::{Action, Config, Marks, Phases};
    ///
    /// kui_core::state! { struct Counter { count: Local<u32> } }
    ///
    /// fn add(counter: &mut Counter, marks: &mut Marks, by: u32) {
    ///     counter.count.edit(marks, |count| *count += by);
    /// }
    ///
    /// let mut phases = Phases::new(Config::default(), || {}, ());
    /// let mut lease = phases.lease();
    /// let st = lease.insert_state(|cx| Counter { count: cx.local(0) });
    /// let plus_two = Action::with(st, 2, add);
    /// lease.fire(&plus_two, ());
    /// lease.fire(&plus_two, ());
    /// assert_eq!(*lease.state(st).unwrap().count.get(&lease), 4);
    /// assert_eq!(plus_two, Action::with(st, 2, add));
    /// assert_ne!(plus_two, Action::with(st, 3, add));
    /// ```
    pub const fn with(state: StateId<S>, message: M, write: fn(&mut S, &mut Marks, M)) -> Self {
        Self {
            reduce: Reduce::StateMsg(write),
            state,
            message,
        }
    }
}

impl<S, M: Copy, A> Clone for Action<S, M, A> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, M: Copy, A> Copy for Action<S, M, A> {}

impl<S, M: PartialEq, A> PartialEq for Action<S, M, A> {
    /// The same form, the same `fn` (by address), state and message: a
    /// state-only action never equals a full one. Two `fn`s the linker
    /// merged have identical bodies, so they are equal; the same `fn` at
    /// two addresses only costs a rebind.
    fn eq(&self, other: &Self) -> bool {
        self.reduce.same(other.reduce) && self.state == other.state && self.message == other.message
    }
}

impl<S, M: Eq, A> Eq for Action<S, M, A> {}

impl<S, M: fmt::Debug, A> fmt::Debug for Action<S, M, A> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Action")
            .field("reduce", &self.reduce)
            .field("state", &self.state)
            .field("message", &self.message)
            .finish()
    }
}

/// What a reducer acts through.
///
/// The window's states, its palette and its motion are here, and what a
/// lease reaches besides (a copy, the focus, a request of the host) is
/// behind [`Self::lease`]. Opaque, so it can gain short forms without
/// changing any reducer.
pub struct ActionCx<'a> {
    lease: Lease<'a>,
}

impl<'a> ActionCx<'a> {
    /// The window's lease, as a handler has it
    /// ([`EventCx::lease`](super::EventCx::lease)).
    ///
    /// It is for what has no method here: read a state or today's date
    /// ([`Lease::state`], [`Lease::today`]), copy
    /// ([`Lease::write_clipboard`]), move the focus ([`Lease::focus`]), ask
    /// the host ([`Lease::host_send`]). The nodes are the view's: a reducer
    /// leaves them, and the states a view reads, to the next Build.
    ///
    /// The focus goes to a node by its id, which the view passes as the
    /// action's message, once the input that fired the action is delivered.
    /// It stays where it is when a focus event fired the action (a field's
    /// `on_blur`) and when the node is under a sheet that is still open: a
    /// sheet closed by its state is open until the next Build. A field that
    /// Enter leaves (an entry field) clears the focus after its action, so
    /// one asked for there is lost.
    ///
    /// A widget may be in its own handler as its action runs: the lease then
    /// finds no body at that widget's node.
    ///
    /// ```
    /// use kui_core::cells::Local;
    /// use kui_core::phase::{Action, ActionCx, Config, Phases, StateId};
    ///
    /// kui_core::state! { struct Account { iban: Local<String> } }
    ///
    /// fn copy_iban(cx: &mut ActionCx<'_>, st: StateId<Account>, (): (), (): ()) {
    ///     let lease = cx.lease();
    ///     let iban = lease.state(st).map(|account| account.iban.get(lease).clone());
    ///     if let Some(iban) = iban {
    ///         lease.write_clipboard(&iban);
    ///     }
    /// }
    ///
    /// let mut phases = Phases::new(Config::default(), || {}, ());
    /// let mut lease = phases.lease();
    /// let st = lease.insert_state(|cx| Account {
    ///     iban: cx.local("DE89 3704".to_owned()),
    /// });
    /// lease.fire(&Action::new(st, (), copy_iban), ());
    /// let (_, copied) = phases.take_clipboard().expect("a copy");
    /// assert_eq!(&*copied, "DE89 3704");
    /// ```
    pub const fn lease(&mut self) -> &mut Lease<'a> {
        &mut self.lease
    }

    /// Write state `id`, any state, as [`Lease::update`] does: its cells'
    /// edits mark their readers for the next frame. `None` when the state
    /// was removed; a reducer drops it, since a removed state's write is
    /// ignored on purpose.
    pub fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R> {
        self.lease.update(id, write)
    }

    /// Set palette slots from `first`, as [`Lease::set_palette`] does: the
    /// next frame publishes them and asks for no lane, so a reducer can
    /// switch a theme's scheme or palette (a button's click) with no
    /// record written again. Cancels any overlapping active palette cross-fade.
    ///
    /// # Errors
    ///
    /// When the slots run past the palette's 2^16; nothing is written.
    pub fn set_palette(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError> {
        self.lease.set_palette(first, entries)
    }

    /// Cross-fade palette slots from `first` from the current on-screen palette
    /// values to `to` in linear premultiplied RGBA over `duration` using
    /// `curve`, as [`Lease::fade_palette`] does.
    ///
    /// # Errors
    ///
    /// When the slots run past the palette's 2^16; nothing is written.
    pub fn fade_palette(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
    ) -> Result<(), PaletteRangeError> {
        self.lease.fade_palette(first, to, duration, curve)
    }

    /// Request an app-level [`MotionMode`], clamped against any stricter OS
    /// cap set via [`Phases::set_motion_cap`](super::Phases::set_motion_cap).
    pub fn set_motion_mode(&mut self, mode: MotionMode) {
        self.lease.set_motion_mode(mode);
    }

    /// Current effective [`MotionMode`] (`min(os_cap, app_mode)`).
    #[must_use]
    pub const fn motion_mode(&self) -> MotionMode {
        self.lease.motion_mode()
    }

    /// Overlay-band emitter table handle (`play`, `retire`, `retire_owner`,
    /// `stats`), matching [`Lease::band`].
    pub const fn band(&mut self) -> Band<'_> {
        self.lease.band()
    }
}

impl Lease<'_> {
    /// Run `action`'s reducer on its state with its message and `arg` (the
    /// short forms ignore `arg`). Its writes are a lease's: they show in
    /// the next frame. A short form's write to a removed state does not
    /// happen.
    ///
    /// A reducer has the whole lease ([`ActionCx::lease`]): after this call
    /// the firing node, a state or a pop-up may be gone, and a focus asked
    /// for now replaces the one the reducer asked for. So a handler fires
    /// last.
    pub fn fire<S: Send + 'static, M: Copy, A>(&mut self, action: &Action<S, M, A>, arg: A) {
        let mut cx = ActionCx {
            lease: self.phases.lease(),
        };
        let Action {
            reduce,
            state,
            message,
        } = *action;
        match reduce {
            Reduce::Full(reduce) => reduce(&mut cx, state, message, arg),
            Reduce::State(write) => {
                cx.update(state, write);
            }
            Reduce::StateMsg(write) => {
                cx.update(state, |st, marks| write(st, marks, message));
            }
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::time::Instant;

    use kui_records::FrameDelta;

    use super::*;
    use crate::cells::Local;
    use crate::input::{Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Stamp, Text};
    use crate::node::{MountSpec, NodeFlags, NodeId, NodeKind};
    use crate::phase::{Body, Config, DemandClass, EventCx, Phases, Untracked};
    use crate::slots::At;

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

    crate::state! {
        /// The palette writes a reducer made, untracked: counting them
        /// marks nothing, so the write alone asks for the frame.
        struct Writes {
            made: Untracked<u64>,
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

    /// Adds one: the state-only form.
    fn bump(count: &mut Count, marks: &mut Marks) {
        count.n.edit(marks, |n| *n += 1);
    }

    /// Doubles: a second state-only reducer, at another address.
    fn double(count: &mut Count, marks: &mut Marks) {
        count.n.edit(marks, |n| *n *= 2);
    }

    /// Adds its message: the state-and-message form.
    fn add_by(count: &mut Count, marks: &mut Marks, by: u64) {
        count.n.edit(marks, |n| *n += by);
    }

    /// Takes its message away: a second message form, at another address.
    fn sub_by(count: &mut Count, marks: &mut Marks, by: u64) {
        count.n.edit(marks, |n| *n -= by);
    }

    /// The full form of [`add_by`], with the short forms' types, so the
    /// three forms can be compared as one `Action` type.
    fn full_add_by(cx: &mut ActionCx<'_>, st: StateId<Count>, by: u64, (): ()) {
        cx.update(st, |count, marks| add_by(count, marks, by));
    }

    /// The full form of [`bump`], with the message `()`.
    fn full_bump(cx: &mut ActionCx<'_>, st: StateId<Count>, (): (), (): ()) {
        cx.update(st, bump);
    }

    fn count(lease: &Lease<'_>, st: StateId<Count>) -> u64 {
        *lease.state(st).expect("the count").n.get(lease)
    }

    /// Writes its message, two entries, into the palette from slot
    /// `first` (the argument), and counts the writes made.
    fn paint_slots(
        cx: &mut ActionCx<'_>,
        st: StateId<Writes>,
        entries: [PaletteEntry; 2],
        first: u16,
    ) {
        if cx.set_palette(first, &entries).is_ok() {
            cx.update(st, |writes, _| *writes.made.get_mut() += 1);
        }
    }

    /// Calms the motion, then copies the count, moves the focus to `to`,
    /// beeps, and fires an action of its own: what only a lease does.
    fn copy_and_go(cx: &mut ActionCx<'_>, st: StateId<Count>, to: NodeId, (): ()) {
        assert_eq!(cx.motion_mode(), MotionMode::Full, "the control");
        cx.set_motion_mode(MotionMode::Calm);
        assert_eq!(cx.motion_mode(), MotionMode::Calm, "read back");
        let lease = cx.lease();
        let n = count(lease, st);
        lease.write_clipboard(&n.to_string());
        lease.focus(Some(to));
        assert_eq!(lease.phases.focused(), None, "not before the key is over");
        lease.beep();
        lease.fire(&Action::on(st, bump), ());
    }

    /// Fires its action on a key.
    struct Fires(Action<Count, NodeId>);

    impl Body for Fires {
        fn event(&mut self, cx: &mut EventCx<'_>, _event: &Event<'_>) -> Handled {
            cx.lease().fire(&self.0, ());
            Handled::Yes
        }
    }

    /// A reducer reaches the window through its lease as a handler does:
    /// fired from a key's handler, it reads a cell, copies it, moves the
    /// focus, which lands once the key is delivered and not before, beeps,
    /// and fires another action. The motion mode it set through its own
    /// method stands.
    #[test]
    fn a_reducer_reaches_the_window_through_its_lease() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Count { n: cx.local(7) });
        let spec = |flags| MountSpec {
            flags,
            ..MountSpec::new(NodeKind::new(1))
        };
        let page = lease.root();
        let field = lease
            .mount(Some(page), At::End, spec(NodeFlags::FOCUSABLE), ())
            .expect("a field");
        let fires = Fires(Action::new(st, field, copy_and_go));
        lease
            .mount(None, At::End, spec(NodeFlags::KEYS), fires)
            .expect("a root that takes keys");
        assert_eq!(phases.focused(), None, "the control: no focus yet");
        assert!(phases.take_clipboard().is_none() && !phases.take_beep());
        let now = Instant::now();
        let mut pending = Pending::new();
        pending.push(Input::Key {
            key: Key::Named(NamedKey::Enter),
            code: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
            text: Text::EMPTY,
            command: None,
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        assert_eq!(phases.focused(), Some(field), "the focus moved");
        let (_, copied) = phases.take_clipboard().expect("a copy");
        assert_eq!(&*copied, "7", "the count as it was read");
        assert!(phases.take_beep());
        assert_eq!(phases.motion_mode(), MotionMode::Calm);
        assert_eq!(count(&phases.lease(), st), 8, "the action it fired");
    }

    #[test]
    fn a_reducer_writes_the_palette_for_the_next_frame() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut delta = FrameDelta::new();
        phases.frame(false, &mut delta);
        delta.reset();
        let st = phases.lease().insert_state(|_| Writes {
            made: Untracked::new(0),
        });
        phases.frame(false, &mut delta);
        delta.reset();
        assert!(!phases.wants_frame(), "the control: nothing waits");
        let entry = PaletteEntry {
            rgba: [0.25, 0.5, 0.75, 1.0],
        };
        let other = PaletteEntry {
            rgba: [0.0, 0.0, 0.0, 0.5],
        };
        let action = Action::new(st, [entry, other], paint_slots);
        phases.lease().fire(&action, 3);
        assert!(phases.wants_frame(), "a palette write asks for a frame");
        assert_eq!(
            phases.pending_class(),
            DemandClass::Paint,
            "of Paint's class"
        );
        let visited = phases.visits().nodes_visited();
        phases.frame(false, &mut delta);
        assert_eq!(
            phases.visits().nodes_visited(),
            visited,
            "it visits no node"
        );
        let writes = delta.palette_writes();
        assert_eq!(writes.len(), 1);
        assert_eq!((writes[0].first, writes[0].count), (3, 2));
        assert_eq!(delta.palette_entries(&writes[0]), [entry, other]);
        delta.reset();
        // Past the last slot: refused, nothing written or asked for.
        let mut lease = phases.lease();
        lease.fire(&action, u16::MAX);
        assert_eq!(
            *lease.state(st).unwrap().made.get(&lease),
            1,
            "one write made"
        );
        assert!(!phases.wants_frame(), "a refused write asks for nothing");
    }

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

    /// Each form runs its own `fn`: the state-only form on the state, the
    /// message form with its message, the full form with the argument too.
    /// The short forms ignore the event's argument, and a removed state is
    /// a write that does not happen in every form.
    #[test]
    fn firing_runs_each_form_on_its_state() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Count { n: cx.local(0) });
        let untouched = lease.insert_state(|cx| Count { n: cx.local(0) });
        lease.fire(&Action::on(st, bump), ());
        assert_eq!(count(&lease, st), 1, "State runs its fn");
        lease.fire(&Action::on(st, bump), 7_u64);
        assert_eq!(count(&lease, st), 2, "State ignores the argument");
        lease.fire(&Action::with(st, 10, add_by), ());
        assert_eq!(count(&lease, st), 12, "StateMsg passes its message");
        lease.fire(&Action::with(st, 3, add_by), 100_u64);
        assert_eq!(count(&lease, st), 15, "StateMsg ignores the argument");
        lease.fire(&Action::new(st, 5, full_add_by), ());
        assert_eq!(count(&lease, st), 20, "Full runs as before");
        lease.fire(&Action::on(st, double), ());
        assert_eq!(count(&lease, st), 40, "the fn named, not another");
        assert_eq!(count(&lease, untouched), 0, "only the action's state");
        assert!(lease.remove_state(st));
        lease.fire(&Action::on(st, bump), ());
        lease.fire(&Action::with(st, 1, add_by), ());
        lease.fire(&Action::new(st, 1, full_add_by), ());
        lease.fire(&Action::on(untouched, bump), ());
        assert_eq!(count(&lease, untouched), 1, "the control still writes");
    }

    /// A short form's write marks its cell's readers as the full form's
    /// does, so it asks for the next frame.
    #[test]
    fn a_short_form_marks_for_the_next_frame() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut delta = FrameDelta::new();
        let st = phases.lease().insert_state(|cx| Count { n: cx.local(0) });
        phases.frame(false, &mut delta);
        delta.reset();
        assert!(!phases.wants_frame(), "the control: nothing waits");
        phases.lease().fire(&Action::on(st, bump), ());
        assert!(phases.wants_frame(), "State marks");
        phases.frame(false, &mut delta);
        delta.reset();
        assert!(!phases.wants_frame(), "the control again");
        phases.lease().fire(&Action::with(st, 2, add_by), ());
        assert!(phases.wants_frame(), "StateMsg marks");
    }

    /// Two actions are equal only in the same form with the same `fn`: a
    /// state-only action never equals a full one, even one that writes the
    /// same, and the message and state still count.
    #[test]
    fn actions_are_equal_by_form_fn_state_and_message() {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut lease = phases.lease();
        let st = lease.insert_state(|cx| Count { n: cx.local(0) });
        let st2 = lease.insert_state(|cx| Count { n: cx.local(0) });
        let on: Action<Count, ()> = Action::on(st, bump);
        assert_eq!(on, Action::on(st, bump));
        assert_ne!(on, Action::on(st, double), "the fn");
        assert_ne!(on, Action::on(st2, bump), "the state");
        assert_ne!(on, Action::new(st, (), full_bump), "State is not Full");
        assert_ne!(Action::new(st, (), full_bump), on, "nor Full State");
        let with: Action<Count, u64> = Action::with(st, 1, add_by);
        assert_eq!(with, Action::with(st, 1, add_by));
        assert_ne!(with, Action::with(st, 2, add_by), "the message");
        assert_ne!(with, Action::with(st, 1, sub_by), "the fn");
        assert_ne!(with, Action::with(st2, 1, add_by), "the state");
        assert_ne!(
            with,
            Action::new(st, 1, full_add_by),
            "StateMsg is not Full"
        );
        assert_ne!(Action::new(st, 1, full_add_by), with, "nor Full StateMsg");
        let full = Action::new(st, 1, full_add_by);
        assert_eq!(full, Action::new(st, 1, full_add_by), "Full as before");
        let shown = format!("{on:?} {with:?} {full:?}");
        for form in ["reduce: State(0x", "reduce: StateMsg(0x", "reduce: Full(0x"] {
            assert!(shown.contains(form), "{shown}");
        }
    }

    /// The form's tag makes an action 8 bytes larger than the `fn` and the
    /// handle it held before the short forms, in debug and release alike,
    /// for a message aligned to 8 bytes or less.
    #[test]
    fn an_action_is_one_tag_larger_than_its_fn_and_handle() {
        type Before = (Reducer<Count, (), ()>, StateId<Count>);
        assert_eq!(size_of::<Action<Count, ()>>(), size_of::<Before>() + 8);
        type BeforeMsg = (Reducer<Count, u64, ()>, StateId<Count>, u64);
        assert_eq!(size_of::<Action<Count, u64>>(), size_of::<BeforeMsg>() + 8);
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
        assert!(shown.starts_with("Action { reduce: Full(0x"), "{shown}");
    }
}
