//! `Local<T>`: state the UI thread owns and mutates in place during ingest.

/// A value the UI thread owns, mutated in place.
///
/// No lock, no atomic, no copy. Its revision counts the edits, so a reader
/// can tell whether it changed since it last looked; the frame's read
/// edges and marks (S4) build on it.
#[derive(Debug, Default)]
pub struct Local<T> {
    value: T,
    revision: u32,
}

impl<T> Local<T> {
    /// A cell holding `value`, at revision 0.
    pub const fn new(value: T) -> Self {
        Self { value, revision: 0 }
    }

    /// The value.
    pub const fn get(&self) -> &T {
        &self.value
    }

    /// Edits so far, wrapping.
    pub const fn revision(&self) -> u32 {
        self.revision
    }

    /// Mutate the value in place; the revision moves on.
    pub fn edit<R>(&mut self, edit: impl FnOnce(&mut T) -> R) -> R {
        self.revision = self.revision.wrapping_add(1);
        edit(&mut self.value)
    }

    /// Replace the value unless it is equal; returns whether it changed.
    pub fn set(&mut self, value: T) -> bool
    where
        T: PartialEq,
    {
        if self.value == value {
            return false;
        }
        self.edit(|old| *old = value);
        true
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn edits_move_the_revision_and_equal_sets_do_not() {
        let mut rows = Local::new(vec![1, 2]);
        rows.edit(|rows| rows.push(3));
        assert_eq!(
            (rows.get().as_slice(), rows.revision()),
            (&[1, 2, 3][..], 1)
        );
        assert!(!rows.set(vec![1, 2, 3]));
        assert_eq!(rows.revision(), 1);
        assert!(rows.set(vec![4]));
        assert_eq!((rows.get().as_slice(), rows.revision()), (&[4][..], 2));
    }
}
