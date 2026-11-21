//! A window's states: app values on the UI thread that hold its locals.

use std::any::Any;
use std::fmt;
use std::marker::PhantomData;

use crate::cells::Local;
use crate::handle::{Handle, Slab};

/// A state of type `S` in a window ([`super::Lease::insert_state`]). It is
/// `Copy` and names its state only as a type; a removed state's id reads
/// nothing.
pub struct StateId<S> {
    handle: Handle<StateBox>,
    state: PhantomData<fn() -> S>,
}

impl<S> Clone for StateId<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for StateId<S> {}

impl<S> PartialEq for StateId<S> {
    fn eq(&self, other: &Self) -> bool {
        self.handle == other.handle
    }
}

impl<S> Eq for StateId<S> {}

impl<S> StateId<S> {
    /// The state's slot, whatever its type.
    pub(crate) const fn key(self) -> StateKey {
        self.handle
    }
}

impl<S> fmt::Debug for StateId<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StateId({:?})", self.handle)
    }
}

/// A state's slot, whatever its type ([`StateId::key`]).
pub(crate) type StateKey = Handle<StateBox>;

/// A state's value and the source ids of the locals made with it.
pub(crate) struct StateBox {
    value: Box<dyn Any + Send>,
    locals: Vec<u32>,
}

/// The local source ids: the UI thread's, past the cells' range. No lock,
/// no atomic.
#[derive(Debug)]
struct Sources {
    next: u32,
    free: Vec<u32>,
}

/// Where a new state's locals get their ids ([`super::Lease::insert_state`]).
pub struct StateCx<'a> {
    sources: &'a mut Sources,
    locals: Vec<u32>,
}

impl StateCx<'_> {
    /// A local holding `value`, with its own source id, freed with the
    /// state.
    ///
    /// # Panics
    ///
    /// When the window has made 2^32 sources at once.
    pub fn local<T>(&mut self, value: T) -> Local<T> {
        let src = self.sources.free.pop().unwrap_or_else(|| {
            let src = self.sources.next;
            self.sources.next = src.checked_add(1).expect("fewer than 2^32 sources");
            src
        });
        self.locals.push(src);
        Local::tracked(value, src)
    }
}

/// A window's states, by [`StateId`].
pub(crate) struct States {
    slab: Slab<StateBox>,
    sources: Sources,
}

impl States {
    /// No state; local ids start at `first`, past the cells' ids.
    pub(crate) const fn new(first: u32) -> Self {
        Self {
            slab: Slab::new(),
            sources: Sources {
                next: first,
                free: Vec::new(),
            },
        }
    }

    pub(crate) fn insert<S: Send + 'static>(
        &mut self,
        make: impl FnOnce(&mut StateCx<'_>) -> S,
    ) -> StateId<S> {
        let mut cx = StateCx {
            sources: &mut self.sources,
            locals: Vec::new(),
        };
        let value = make(&mut cx);
        let locals = cx.locals;
        StateId {
            handle: self.slab.insert(StateBox {
                value: Box::new(value),
                locals,
            }),
            state: PhantomData,
        }
    }

    /// Remove a state and drop it; its locals' ids are free to reuse.
    /// Returns whether it existed.
    pub(crate) fn remove<S: Send + 'static>(&mut self, id: StateId<S>) -> bool {
        if self.get(id).is_none() {
            return false;
        }
        let Some(state) = self.slab.remove(id.handle) else {
            return false;
        };
        self.sources.free.extend(state.locals);
        true
    }

    pub(crate) fn get<S: Send + 'static>(&self, id: StateId<S>) -> Option<&S> {
        self.slab.get(id.handle)?.value.downcast_ref()
    }

    pub(crate) fn get_mut<S: Send + 'static>(&mut self, id: StateId<S>) -> Option<&mut S> {
        self.slab.get_mut(id.handle)?.value.downcast_mut()
    }
}

impl fmt::Debug for States {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("States")
            .field("states", &self.slab.len())
            .field("sources", &self.sources)
            .finish()
    }
}
