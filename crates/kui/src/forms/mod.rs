//! Reactive forms framework.
//!
//! Inspired by Angular Reactive Forms. Provides typed [`FormControl`]
//! containers with composable synchronous and asynchronous validators,
//! [`FormGroup`] for struct-shaped aggregation, [`FormArray`] for
//! homogeneous list aggregation, a [`FormBuilder`] sugar layer, and a
//! `text_field_adapter` that wires a [`FormControl<T>`] to the existing
//! [`TextField`](crate::component::TextField) primitive.
//!
//! ## At a glance
//!
//! ```ignore
//! use kui::forms::{FormControl, Validators, UpdateOn};
//!
//! let speed: FormControl<f32> = FormControl::from_str_display(1.0_f32)
//!     .validator(Validators::finite_f32())
//!     .validator(Validators::min(0.0_f32))
//!     .update_on(UpdateOn::Blur)
//!     .on_valid_change(|v: &f32| println!("speed -> {v}"));
//! ```
//!
//! See the module-level docs of each submodule for details.

mod array;
mod builder;
mod control;
mod error;
mod group;
mod status;
mod text_field_adapter;
mod validator;
mod validators;

pub use array::FormArray;
pub use builder::FormBuilder;
pub use control::{AnyFormControl, FormControl};
pub use error::{ValidationError, ValidationErrorParams};
pub use group::{FormGroup, FormGroupState};
pub use kui_macros::FormGroupState;
pub use status::{FormStatus, UpdateOn};
pub use text_field_adapter::{form_field, form_text_field};
pub use validator::{AsyncValidator, BoxValidationFuture, Validator};
pub use validators::Validators;
