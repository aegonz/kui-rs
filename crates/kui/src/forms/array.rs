//! [`FormArray<T>`] — ordered list of homogeneous [`FormControl<T>`]s.
//!
//! Mirrors Angular Reactive Forms' `FormArray`. Aggregates the
//! children's status/touched/dirty/errors and surfaces them as
//! observables that views can watch.

use std::sync::Arc;

use parking_lot::RwLock;

use crate::state::{Observable, Subscription};

use super::control::{AnyFormControl, FormControl};
use super::error::ValidationError;
use super::status::FormStatus;

/// Roll-up state plus held subscriptions for each child control.
struct FormArrayInner<T> {
    controls: RwLock<Vec<FormControl<T>>>,
    status: Observable<FormStatus>,
    touched: Observable<bool>,
    dirty: Observable<bool>,
    len: Observable<usize>,
    /// Active subscriptions on every child observable; kept alive so
    /// drops trigger unsubscribe.
    subscriptions: RwLock<Vec<Subscription>>,
}

/// Ordered list of homogeneous [`FormControl<T>`]s.
///
/// Cheap to clone (Arc-backed). Adding or removing a child re-wires
/// the internal subscriptions and recomputes the roll-up state.
pub struct FormArray<T> {
    inner: Arc<FormArrayInner<T>>,
}

impl<T> Clone for FormArray<T> {
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
        }
    }
}

impl<T> Default for FormArray<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn default() -> Self {
        Self::new()
    }
}

impl<T> FormArray<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// Build an empty array.
    pub fn new() -> Self {
        let arr = Self {
            inner: Arc::new(FormArrayInner {
                controls: RwLock::new(Vec::new()),
                status: Observable::new(FormStatus::Valid),
                touched: Observable::new(false),
                dirty: Observable::new(false),
                len: Observable::new(0),
                subscriptions: RwLock::new(Vec::new()),
            }),
        };
        arr.recompute();
        arr
    }

    /// Build an array pre-populated with `controls`.
    pub fn from_controls<I: IntoIterator<Item = FormControl<T>>>(controls: I) -> Self {
        let arr = Self::new();
        for c in controls {
            arr.push(c);
        }
        arr
    }

    /// Append a child control.
    pub fn push(&self, ctrl: FormControl<T>) {
        {
            let mut controls = self.inner.controls.write();
            controls.push(ctrl);
        }
        self.rewire();
    }

    /// Remove the child at `index` and return it. Returns `None` if
    /// out of bounds.
    pub fn remove(&self, index: usize) -> Option<FormControl<T>> {
        let removed = {
            let mut controls = self.inner.controls.write();
            if index >= controls.len() {
                None
            } else {
                Some(controls.remove(index))
            }
        };
        if removed.is_some() {
            self.rewire();
        }
        removed
    }

    /// Drop all children.
    pub fn clear(&self) {
        {
            let mut controls = self.inner.controls.write();
            controls.clear();
        }
        self.rewire();
    }

    /// Get a clone of the child at `index`.
    pub fn at(&self, index: usize) -> Option<FormControl<T>> {
        self.inner.controls.read().get(index).cloned()
    }

    /// Snapshot of the number of children.
    pub fn peek_len(&self) -> usize {
        self.inner.controls.read().len()
    }

    // --- observable accessors ---

    /// Length observable.
    pub fn len(&self) -> Observable<usize> {
        self.inner.len.clone()
    }

    /// Roll-up status. `Pending` if any child is `Pending`; else
    /// `Invalid` if any child is `Invalid`; else `Valid`.
    pub fn status(&self) -> Observable<FormStatus> {
        self.inner.status.clone()
    }

    /// `true` if ANY child is touched. (Matches Angular semantics.)
    pub fn touched(&self) -> Observable<bool> {
        self.inner.touched.clone()
    }

    /// `true` if ANY child is dirty. (Matches Angular semantics.)
    pub fn dirty(&self) -> Observable<bool> {
        self.inner.dirty.clone()
    }

    /// Snapshot of every child's parsed value, in order.
    pub fn peek_values(&self) -> Vec<Option<T>> {
        self.inner
            .controls
            .read()
            .iter()
            .map(FormControl::peek_value)
            .collect()
    }

    /// Snapshot of every child's error list, keyed by index.
    pub fn peek_errors(&self) -> Vec<(usize, ValidationError)> {
        let controls = self.inner.controls.read();
        let mut out = Vec::new();
        for (idx, c) in controls.iter().enumerate() {
            for err in c.errors().peek() {
                out.push((idx, err));
            }
        }
        out
    }

    // --- internal ---

    fn rewire(&self) {
        // Drop old subscriptions first so notify cycles for the
        // children we're about to re-subscribe to don't double-fire.
        self.inner.subscriptions.write().clear();
        let mut subs = Vec::new();
        let controls = self.inner.controls.read();
        for c in controls.iter() {
            let arr = self.clone();
            subs.push(c.status().subscribe_changes(move |_| arr.recompute()));
            let arr = self.clone();
            subs.push(c.touched().subscribe_changes(move |_| arr.recompute()));
            let arr = self.clone();
            subs.push(c.dirty().subscribe_changes(move |_| arr.recompute()));
        }
        drop(controls);
        *self.inner.subscriptions.write() = subs;
        self.recompute();
    }

    fn recompute(&self) {
        let controls = self.inner.controls.read();
        let len = controls.len();
        let mut any_pending = false;
        let mut any_invalid = false;
        let mut any_touched = false;
        let mut any_dirty = false;
        for c in controls.iter() {
            match c.peek_status() {
                FormStatus::Pending => any_pending = true,
                FormStatus::Invalid => any_invalid = true,
                FormStatus::Valid => {}
            }
            if c.touched().peek() {
                any_touched = true;
            }
            if c.dirty().peek() {
                any_dirty = true;
            }
        }
        let status = if any_pending {
            FormStatus::Pending
        } else if any_invalid {
            FormStatus::Invalid
        } else {
            FormStatus::Valid
        };
        drop(controls);
        self.inner.len.set(len);
        self.inner.status.set(status);
        self.inner.touched.set(any_touched);
        self.inner.dirty.set(any_dirty);
    }
}

impl<T> AnyFormControl for FormArray<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn any_status(&self) -> Observable<FormStatus> {
        self.status()
    }
    fn any_touched(&self) -> Observable<bool> {
        self.touched()
    }
    fn any_dirty(&self) -> Observable<bool> {
        self.dirty()
    }
    fn any_errors(&self, path: &str) -> Vec<(String, ValidationError)> {
        let controls = self.inner.controls.read();
        let mut out = Vec::new();
        for (idx, c) in controls.iter().enumerate() {
            let child_path = if path.is_empty() {
                format!("[{idx}]")
            } else {
                format!("{path}[{idx}]")
            };
            for (suffix, err) in c.any_errors(&child_path) {
                out.push((suffix, err));
            }
        }
        out
    }
    fn any_reset(&self) {
        for c in self.inner.controls.read().iter() {
            c.any_reset();
        }
        self.recompute();
    }
    fn any_mark_touched(&self) {
        for c in self.inner.controls.read().iter() {
            c.any_mark_touched();
        }
        self.recompute();
    }
    fn any_commit(&self) {
        for c in self.inner.controls.read().iter() {
            c.any_commit();
        }
        self.recompute();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forms::Validators;

    fn invalid_speed_ctrl(initial: f32) -> FormControl<f32> {
        FormControl::<f32>::from_str_display(initial).validator(Validators::min(0.0_f32))
    }

    #[test]
    fn new_is_empty_and_valid() {
        let arr: FormArray<f32> = FormArray::new();
        assert_eq!(arr.peek_len(), 0);
        assert_eq!(arr.status().peek(), FormStatus::Valid);
        assert!(!arr.touched().peek());
        assert!(!arr.dirty().peek());
    }

    #[test]
    fn push_increments_length_observable() {
        let arr = FormArray::<f32>::new();
        arr.push(FormControl::from_str_display(1.0));
        arr.push(FormControl::from_str_display(2.0));
        assert_eq!(arr.peek_len(), 2);
        assert_eq!(arr.len().peek(), 2);
    }

    #[test]
    fn status_rolls_up_invalid_if_any_child_invalid() {
        let arr = FormArray::<f32>::new();
        arr.push(invalid_speed_ctrl(1.0));
        arr.push(invalid_speed_ctrl(-1.0));
        assert_eq!(arr.status().peek(), FormStatus::Invalid);
    }

    #[test]
    fn status_recomputes_after_child_state_change() {
        let arr = FormArray::<f32>::new();
        let bad = invalid_speed_ctrl(-1.0);
        arr.push(bad.clone());
        assert_eq!(arr.status().peek(), FormStatus::Invalid);
        bad.reset(2.0);
        assert_eq!(arr.status().peek(), FormStatus::Valid);
    }

    #[test]
    fn remove_returns_control_and_updates_status() {
        let arr = FormArray::<f32>::new();
        let bad = invalid_speed_ctrl(-1.0);
        arr.push(invalid_speed_ctrl(1.0));
        arr.push(bad);
        assert_eq!(arr.status().peek(), FormStatus::Invalid);
        let removed = arr.remove(1).expect("expected control");
        assert_eq!(removed.peek_value(), None);
        assert_eq!(arr.peek_len(), 1);
        assert_eq!(arr.status().peek(), FormStatus::Valid);
    }

    #[test]
    fn remove_out_of_bounds_returns_none() {
        let arr = FormArray::<f32>::new();
        assert!(arr.remove(7).is_none());
    }

    #[test]
    fn clear_drops_all_children() {
        let arr = FormArray::<f32>::new();
        arr.push(invalid_speed_ctrl(-1.0));
        arr.push(invalid_speed_ctrl(-2.0));
        arr.clear();
        assert_eq!(arr.peek_len(), 0);
        assert_eq!(arr.status().peek(), FormStatus::Valid);
    }

    #[test]
    fn at_returns_clone_of_child() {
        let arr = FormArray::<f32>::new();
        arr.push(FormControl::from_str_display(1.0));
        let c = arr.at(0).expect("expected control");
        c.set_value(7.5);
        // Mutation visible through array via re-fetch.
        assert_eq!(arr.at(0).unwrap().peek_value(), Some(7.5));
    }

    #[test]
    fn peek_values_and_peek_errors_reflect_children() {
        let arr = FormArray::<f32>::new();
        arr.push(invalid_speed_ctrl(1.0));
        arr.push(invalid_speed_ctrl(-1.0));
        let values = arr.peek_values();
        assert_eq!(values, vec![Some(1.0), None]);
        let errors = arr.peek_errors();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, 1);
        assert_eq!(errors[0].1.code, "min");
    }

    #[test]
    fn touched_rolls_up_to_any() {
        let arr = FormArray::<f32>::new();
        let c = FormControl::<f32>::from_str_display(1.0);
        arr.push(c.clone());
        assert!(!arr.touched().peek());
        c.mark_touched();
        assert!(arr.touched().peek());
    }

    #[test]
    fn from_controls_seeds_state() {
        let arr = FormArray::from_controls(vec![
            FormControl::<f32>::from_str_display(1.0),
            FormControl::<f32>::from_str_display(2.0),
        ]);
        assert_eq!(arr.peek_len(), 2);
    }
}
