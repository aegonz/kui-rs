//! [`FormBuilder`] — ergonomic constructors for the common cases.
//!
//! `FormBuilder` is a marker type carrying associated functions; it has
//! no state. Use it to skip the verbose `FormControl::from_str_display`
//! / `FormArray::new` / `FormGroup::new` invocations when the defaults
//! are fine.

use std::fmt::Display;
use std::str::FromStr;

use super::array::FormArray;
use super::control::FormControl;
use super::group::{FormGroup, FormGroupState};

/// Convenience constructors mirroring Angular's `FormBuilder`.
pub struct FormBuilder;

impl FormBuilder {
    /// Build a [`FormControl<T>`] for a type that has `FromStr +
    /// Display`. Equivalent to
    /// [`FormControl::from_str_display`].
    pub fn control<T>(initial: T) -> FormControl<T>
    where
        T: Clone + PartialEq + Send + Sync + FromStr + Display + 'static,
        <T as FromStr>::Err: Display,
    {
        FormControl::from_str_display(initial)
    }

    /// Build an empty [`FormArray<T>`].
    pub fn array<T>() -> FormArray<T>
    where
        T: Clone + PartialEq + Send + Sync + 'static,
    {
        FormArray::new()
    }

    /// Build a [`FormArray<T>`] pre-populated with the given children.
    pub fn array_of<T, I>(controls: I) -> FormArray<T>
    where
        T: Clone + PartialEq + Send + Sync + 'static,
        I: IntoIterator<Item = FormControl<T>>,
    {
        FormArray::from_controls(controls)
    }

    /// Build a [`FormGroup<S>`] around the given state.
    pub fn group<S: FormGroupState>(state: S) -> FormGroup<S> {
        FormGroup::new(state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forms::{AnyFormControl, FormStatus, Validators};

    #[test]
    fn control_builds_via_from_str_display() {
        let c: FormControl<f32> = FormBuilder::control(1.5_f32);
        assert_eq!(c.peek_value(), Some(1.5));
    }

    #[test]
    fn array_is_empty_by_default() {
        let a: FormArray<f32> = FormBuilder::array();
        assert_eq!(a.peek_len(), 0);
    }

    #[test]
    fn array_of_seeds_children() {
        let a = FormBuilder::array_of(vec![
            FormControl::<f32>::from_str_display(1.0),
            FormControl::<f32>::from_str_display(2.0),
        ]);
        assert_eq!(a.peek_len(), 2);
    }

    #[test]
    fn group_wraps_state() {
        struct Empty;
        impl FormGroupState for Empty {
            fn visit(&self, _: &mut dyn FnMut(&str, &dyn AnyFormControl)) {}
        }
        let g = FormBuilder::group(Empty);
        assert_eq!(g.status().peek(), FormStatus::Valid);
    }

    #[test]
    fn control_supports_validator_chain() {
        let c: FormControl<f32> = FormBuilder::control(1.0_f32).validator(Validators::min(0.0_f32));
        c.handle_text_input("-1");
        c.commit();
        assert_eq!(c.peek_status(), FormStatus::Invalid);
    }
}
