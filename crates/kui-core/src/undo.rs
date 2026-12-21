//! A window's app-level undo: the edits an app pushes onto its window's
//! undo hub, and what a text field's own typing history shares with it.
//!
//! An app applies a change, then pushes the edit that reverses it
//! ([`Lease::undo_push`]); the edit holds what it needs to undo and redo
//! itself ([`UndoEdit`]). The edits one input pushes (one click, one
//! command) form one group, which one Undo reverses; a push outside any
//! input (an ingest's apply, a setup) is a group of its own, unless it
//! joins a named earlier one ([`Lease::undo_push_into`]). The hub keeps
//! one typed list per edit type, so an app's own edit enum and a library's
//! edit type share one stack with no box per push.
//!
//! Undo goes along the key route that menu commands take: the focused text
//! field keeps its own typing history and answers while its group is the
//! newer ([`Tier`]); otherwise the window's hub undoes its newest group,
//! unless a modal pop-up (a sheet, an alert) is open over the app: then the
//! hub is out of reach, as the app is.
//! Every group in either place takes a stamp from one per-window sequence,
//! so Undo always reverses the newest change and Redo the last one undone,
//! and any new change voids both redo lists through the window's epoch,
//! but typing in a modal pop-up's field spares the hub's.
//!
//! ```
//! use kui_core::phase::{Config, Lease, Phases};
//! use kui_core::undo::{Outcome, UndoEdit};
//! use kui_types::{Command, MenuText};
//!
//! /// Renames the window's title state from `from` to `to`.
//! struct Rename {
//!     doc: kui_core::phase::StateId<String>,
//!     from: String,
//!     to: String,
//! }
//!
//! impl UndoEdit for Rename {
//!     fn name(&self) -> MenuText {
//!         MenuText::from_static("Rename")
//!     }
//!     fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
//!         let from = self.from.clone();
//!         cx.update(self.doc, |doc, _| *doc = from)
//!             .map_or(Outcome::Gone, |()| Outcome::Done)
//!     }
//!     fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
//!         let to = self.to.clone();
//!         cx.update(self.doc, |doc, _| *doc = to)
//!             .map_or(Outcome::Gone, |()| Outcome::Done)
//!     }
//! }
//!
//! let mut phases = Phases::new(Config::default(), || {}, ());
//! let mut lease = phases.lease();
//! let doc = lease.insert_state(|_| String::from("Notes"));
//! lease.update(doc, |doc, _| *doc = String::from("Plans"));
//! lease.undo_push(Rename {
//!     doc,
//!     from: String::from("Notes"),
//!     to: String::from("Plans"),
//! });
//! assert_eq!(lease.undo_state().undo_name.as_str(), "Rename");
//! assert!(phases.app_undo(Command::Undo));
//! assert_eq!(phases.lease().state(doc).map(String::as_str), Some("Notes"));
//! ```

use core::fmt;

use kui_types::MenuText;

use crate::phase::Lease;

/// One reversible app change, pushed after the app applied it
/// ([`Lease::undo_push`]): it holds what it needs to undo and redo itself.
///
/// An edit that left the process (a sent message, a request) is not
/// undoable by replay: the hub never repeats it, so it is no edit.
pub trait UndoEdit: Send + 'static {
    /// The action's name, shown after "Undo" and "Redo" ("Categorize"); an
    /// empty one shows a plain "Undo". A group shows its first edit's name
    /// unless it was named ([`Lease::undo_name`]).
    fn name(&self) -> MenuText;

    /// Reverse the change. [`Outcome::Gone`] when its target no longer
    /// exists (a sync removed the row): the hub then puts back what the
    /// group's other edits undid, drops the group and beeps.
    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome;

    /// Apply the change again, after an undo; [`Outcome::Gone`] as for
    /// [`Self::undo`].
    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome;

    /// Fold `next`, the change that followed this one, into this edit, so
    /// one Undo reverses both (ten nudges of a slider within a second).
    /// `next` is moved, never cloned; `Err(next)` hands it back to be its
    /// own group. The hub asks only while this edit is its group's only
    /// edit, the window's newest change, of the same type, with no undo or
    /// redo since, and pushed at most a second before. Merges nothing by
    /// default.
    fn merge(&mut self, next: Self) -> Result<(), Self>
    where
        Self: Sized,
    {
        Err(next)
    }

    /// The bytes this edit holds on the heap, for the hub's memory bound
    /// ([`UndoLimits::heap_bytes`]); the hub adds the edit's own size. None
    /// by default.
    fn heap_bytes(&self) -> usize {
        0
    }
}

/// What an edit's undo or redo did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The change was reversed, or applied again.
    Done,
    /// Its target no longer exists: nothing was changed.
    Gone,
}

/// The most a window's hub keeps, counted over its undo and redo lists
/// together: when a change passes either bound, the oldest group goes
/// first. The newest group is kept whatever it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UndoLimits {
    /// The most groups (at least one is kept).
    pub groups: u32,
    /// The most bytes of edits: each edit's size plus its
    /// [`UndoEdit::heap_bytes`].
    pub heap_bytes: usize,
}

impl UndoLimits {
    /// 100 groups and 16 MiB.
    pub const DEFAULT: Self = Self {
        groups: 100,
        heap_bytes: 16 << 20,
    };
}

impl Default for UndoLimits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A group of the window's hub, by its stamp.
///
/// [`Lease::undo_push`] returns the one an edit landed in, and
/// [`Lease::undo_push_into`] joins it while it is still the window's newest
/// change and not undone (a request's edit and its reply's, which arrive in
/// different steps).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GroupId(pub(crate) u64);

impl GroupId {
    /// No group: what a push the hub refused returns (one made while the
    /// hub runs an edit's undo or redo). Joining it makes a new group.
    pub const NONE: Self = Self(0);

    /// The group's stamp in the window's one sequence (0 for
    /// [`Self::NONE`]).
    #[must_use]
    pub const fn stamp(self) -> u64 {
        self.0
    }
}

/// A text field's own history.
///
/// The field reports it to its window
/// ([`EventCx::set_text_undo`](crate::phase::EventCx::set_text_undo)) and
/// asks with it which tier answers Undo or Redo
/// ([`EventCx::undo_tier`](crate::phase::EventCx::undo_tier)).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextUndo {
    /// The stamp of the field's newest group it can undo
    /// ([`EventCx::undo_stamp`](crate::phase::EventCx::undo_stamp) gave it when the group opened).
    pub undo_top: Option<u64>,
    /// The stamp of the group the field can redo next: the one it undid
    /// last.
    pub redo_top: Option<u64>,
    /// The window's epoch ([`UndoState::epoch`]) when the field last undid:
    /// its redo list holds only while the epoch does.
    pub redo_epoch: u32,
    /// A composition is open in the field: Undo and Redo change nothing
    /// there, so the Edit menu greys both titles.
    pub composing: bool,
    /// Which of the field's values the report is for: a number the field
    /// picks (a text field gives its value's own), or 0 for none: an empty
    /// report, or one no write voids (a password field's). A write voids
    /// the report only for the value it wrote, so a write to a value the
    /// field showed before it was bound to another leaves the report of the
    /// one it shows.
    pub value: u32,
}

/// Which tier answers an Undo or a Redo ([`EventCx::undo_tier`](crate::phase::EventCx::undo_tier)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// The focused text field's history.
    Field,
    /// The window's hub.
    App,
    /// Neither holds anything to undo (or redo), or only the hub does while
    /// a modal pop-up is open over the app: the command beeps.
    Neither,
}

/// The window's hub as it stands ([`Lease::undo_state`]): what Undo and
/// Redo would reverse or apply, and the window's sequence.
///
/// A modal pop-up open over the app does not change it, though the key and
/// the menu then pass the hub over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct UndoState {
    /// The hub holds a group to undo.
    pub can_undo: bool,
    /// The hub holds a group to redo.
    pub can_redo: bool,
    /// The newest group's name (empty: a plain "Undo").
    pub undo_name: MenuText,
    /// The name of the group Redo applies next.
    pub redo_name: MenuText,
    /// The newest group's stamp.
    pub undo_top: Option<u64>,
    /// The stamp of the group Redo applies next: the one undone last.
    pub redo_top: Option<u64>,
    /// The window's epoch, which every new change moves (a push, merged or
    /// not; a field's new group; [`Lease::undo_clear`]). A text field
    /// records it at each of its undos, and its redo list holds only while
    /// it does.
    pub epoch: u32,
    /// The window's newest stamp, taken by either tier (0: none yet), and
    /// by every run of a hub group, which no group holds. A text field
    /// extends its open group only while that group's stamp is still this
    /// one, so after a hub Undo or Redo its typing opens a new group.
    pub newest: u64,
}

/// The two words of [`UndoState`] a text field reads around each edit
/// ([`Lease::undo_mark`](crate::phase::Lease::undo_mark)), copied without
/// the rest.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UndoMark {
    /// [`UndoState::epoch`].
    pub epoch: u32,
    /// [`UndoState::newest`].
    pub newest: u64,
}

/// [`UndoEdit`] without `merge`, so it can sit behind a pointer
/// ([`DynEdit`]): every `UndoEdit` is one. Its methods have their own
/// names, so a type that is both never makes `edit.name()` ambiguous.
pub trait ErasedEdit: Send + 'static {
    /// [`UndoEdit::name`].
    fn erased_name(&self) -> MenuText;
    /// [`UndoEdit::undo`].
    fn erased_undo(&mut self, cx: &mut Lease<'_>) -> Outcome;
    /// [`UndoEdit::redo`].
    fn erased_redo(&mut self, cx: &mut Lease<'_>) -> Outcome;
    /// [`UndoEdit::heap_bytes`].
    fn erased_heap_bytes(&self) -> usize;
}

impl<E: UndoEdit> ErasedEdit for E {
    fn erased_name(&self) -> MenuText {
        self.name()
    }

    fn erased_undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.undo(cx)
    }

    fn erased_redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.redo(cx)
    }

    fn erased_heap_bytes(&self) -> usize {
        self.heap_bytes()
    }
}

/// An edit of any type, boxed, for an app whose set of edit types is open
/// ended.
///
/// The hub keeps a typed list for each of the first eight edit types a
/// window pushes; a ninth type's edits are boxed as this, one box per push
/// (a debug build warns once). A boxed edit never merges: its
/// [`UndoEdit::merge`] cannot see the edit's own type.
pub struct DynEdit(pub Box<dyn ErasedEdit>);

impl DynEdit {
    /// `edit`, boxed.
    pub fn new(edit: impl UndoEdit) -> Self {
        Self(Box::new(edit))
    }
}

impl fmt::Debug for DynEdit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("DynEdit")
            .field(&self.0.erased_name())
            .finish()
    }
}

impl UndoEdit for DynEdit {
    fn name(&self) -> MenuText {
        self.0.erased_name()
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.0.erased_undo(cx)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.0.erased_redo(cx)
    }

    /// The boxed edit's size and its own heap bytes.
    fn heap_bytes(&self) -> usize {
        size_of_val(&*self.0).saturating_add(self.0.erased_heap_bytes())
    }
}
