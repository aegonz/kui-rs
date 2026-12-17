//! `Local<T>`: state the UI thread owns and mutates in place.

use crate::phase::{Lease, Marks};

/// A value the UI thread owns, mutated in place: no lock, no atomic, no
/// copy.
///
/// A local lives in a state and is made with it (`StateCx::local`), which
/// gives it its source id in the window. A phase reads it through its
/// `Rd`, which records the reader; an edit pushes the id onto the window's
/// [`Marks`], and the next propagation marks the readers. Outside the
/// phases, [`Self::get`] reads it untracked with the window's [`Lease`].
/// Its `Debug` prints its source id only: printing the value would read it
/// untracked.
pub struct Local<T> {
    value: T,
    src: u32,
    revision: u32,
}

impl<T> Local<T> {
    /// A local with source id `src`, at revision 0.
    pub(crate) const fn tracked(value: T, src: u32) -> Self {
        Self {
            value,
            src,
            revision: 0,
        }
    }

    /// Its source id in the window, as `Phases::reads` lists it.
    pub const fn src(&self) -> u32 {
        self.src
    }

    /// The value, for a tracked read that recorded its edge.
    pub(crate) const fn value(&self) -> &T {
        &self.value
    }

    /// The edit count, for a tracked read that recorded its edge.
    pub(crate) const fn edits(&self) -> u32 {
        self.revision
    }

    /// The value, read untracked outside the phases.
    pub const fn get(&self, _lease: &Lease<'_>) -> &T {
        &self.value
    }

    /// The value, read untracked through exclusive access: how a writer
    /// (`fn(&mut self, &mut Marks, ..)`) reads its own cells. It pushes no
    /// mark. Phase code holds `&S`, so it cannot call this and miss its
    /// edge; it reads through its `Rd`.
    pub const fn current(&mut self) -> &T {
        &self.value
    }

    /// Whether the local's last edit still waits among the window's marks:
    /// it was edited since the window last propagated them (each frame's
    /// propagate, a lane boundary's, a covered window's ingest, or a change
    /// of the window's locale facts when no other mark waited, which takes
    /// the writes of the app's locale handlers with it). An inbox
    /// apply reads it to tell a write made for the frame it joins from an
    /// older one; a `set` to an equal value marks nothing, so a local kept
    /// for the purpose is bumped with [`Self::edit`]. One pass over the
    /// waiting marks; it keeps nothing.
    pub fn marked(&self, marks: &Marks) -> bool {
        marks.holds(self.src)
    }

    /// Edits so far, wrapping, read untracked outside the phases.
    pub const fn revision(&self, _lease: &Lease<'_>) -> u32 {
        self.revision
    }

    /// Mutate the value in place and mark its readers.
    pub fn edit<R>(&mut self, marks: &mut Marks, edit: impl FnOnce(&mut T) -> R) -> R {
        self.revision = self.revision.wrapping_add(1);
        marks.push(self.src);
        edit(&mut self.value)
    }

    /// Mutate the value in place, marking its readers only when `edit`
    /// reports that the value changed (`(_, true)`).
    pub fn edit_if<R>(&mut self, marks: &mut Marks, edit: impl FnOnce(&mut T) -> (R, bool)) -> R {
        let (out, changed) = edit(&mut self.value);
        if changed {
            self.revision = self.revision.wrapping_add(1);
            marks.push(self.src);
        }
        out
    }

    /// Replace the value and mark its readers, unless it is equal; returns
    /// whether it changed.
    pub fn set(&mut self, marks: &mut Marks, value: T) -> bool
    where
        T: PartialEq,
    {
        if self.value == value {
            return false;
        }
        self.edit(marks, |old| *old = value);
        true
    }
}

impl<T> std::fmt::Debug for Local<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Local")
            .field("src", &self.src)
            .finish_non_exhaustive()
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    /// A local's `Debug` names its id, never its value: formatting it is
    /// no untracked read.
    #[test]
    fn debug_prints_the_id_only() {
        let secret = Local::tracked(String::from("secret"), 41);
        let shown = format!("{secret:?}");
        assert_eq!(shown, "Local { src: 41, .. }");
        assert!(!shown.contains("secret"));
    }

    #[test]
    fn edits_mark_and_equal_sets_do_not() {
        let mut marks = Marks::new();
        let mut rows = Local::tracked(vec![1, 2], 7);
        rows.edit(&mut marks, |rows| rows.push(3));
        assert_eq!(
            (rows.value().as_slice(), rows.revision),
            (&[1, 2, 3][..], 1)
        );
        assert!(!rows.set(&mut marks, vec![1, 2, 3]));
        assert!(rows.set(&mut marks, vec![4]));
        assert_eq!((rows.value().as_slice(), rows.revision), (&[4][..], 2));
        // Two edits in a row are one mark.
        assert_eq!(marks.srcs(), [7]);
        let mut other = Local::tracked(0, 8);
        other.set(&mut marks, 1);
        rows.set(&mut marks, vec![5]);
        assert_eq!(marks.srcs(), [7, 8, 7]);

        let mut marks2 = Marks::new();
        let before_rev = rows.revision;
        let unchanged = rows.edit_if(&mut marks2, |r| (r.len(), false));
        assert_eq!(unchanged, 1);
        assert_eq!(rows.revision, before_rev);
        assert!(marks2.srcs().is_empty());
        let pushed = rows.edit_if(&mut marks2, |r| {
            r.push(9);
            (r.len(), true)
        });
        assert_eq!(pushed, 2);
        assert_eq!(rows.revision, before_rev + 1);
        assert_eq!(marks2.srcs(), [7]);
    }

    /// `marked`: an edit waits until the marks are propagated (cleared); an
    /// equal `set` marks nothing; another local's mark is not this one's.
    #[test]
    fn marked_while_the_edit_waits() {
        let mut marks = Marks::new();
        let mut at = Local::tracked(0_u32, 5);
        let mut other = Local::tracked(0_u32, 6);
        assert!(!at.marked(&marks));
        other.edit(&mut marks, |n| *n += 1);
        assert!(!at.marked(&marks), "another local's mark");
        at.edit(&mut marks, |n| *n += 1);
        assert!(at.marked(&marks));
        marks.clear();
        assert!(!at.marked(&marks), "propagated");
        assert!(!at.set(&mut marks, 1));
        assert!(!at.marked(&marks), "an equal set marks nothing");
    }
}
