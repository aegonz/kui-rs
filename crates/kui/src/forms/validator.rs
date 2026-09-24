//! [`Validator`] and [`AsyncValidator`] traits.
//!
//! Both traits have blanket impls for matching closures, so consumers
//! can pass either:
//!
//! ```ignore
//! ctrl.validator(Validators::min(0.0));      // built-in struct returned as `impl Validator<T>`
//! ctrl.validator(|v: &f32| if *v == 0.0 {    // ad-hoc closure
//!     Some(ValidationError::new("nonzero", "must be non-zero"))
//! } else {
//!     None
//! });
//! ```
//!
//! Validators are pure: must not mutate external state, must be
//! deterministic over their input. They run on the thread that wrote
//! the form control (typically the UI thread), so heavy work belongs in
//! an [`AsyncValidator`] instead.

use std::future::Future;
use std::pin::Pin;

use super::error::ValidationError;

/// A boxed, type-erased future returned by [`AsyncValidator::validate`].
pub type BoxValidationFuture =
    Pin<Box<dyn Future<Output = Option<ValidationError>> + Send + 'static>>;

/// Synchronous validator over a parsed value `T`.
///
/// `validate` returns `None` to signal "valid" and `Some(err)` to signal
/// failure. Implementations must be pure and re-entrant.
pub trait Validator<T>: Send + Sync + 'static {
    /// Validate `value`. Returns `None` if valid.
    fn validate(&self, value: &T) -> Option<ValidationError>;
}

impl<T, F> Validator<T> for F
where
    F: Fn(&T) -> Option<ValidationError> + Send + Sync + 'static,
{
    fn validate(&self, value: &T) -> Option<ValidationError> {
        self(value)
    }
}

/// Asynchronous validator over a parsed value `T`.
///
/// Use for checks that require I/O: "username already taken",
/// server-side bounds, remote pattern lookup, etc. The framework runs
/// async validators only after every sync validator has passed; status
/// transitions to [`FormStatus::Pending`](super::FormStatus::Pending)
/// during the wait.
///
/// The future must be `Send + 'static` so the framework can drive it on
/// the tokio runtime.
pub trait AsyncValidator<T>: Send + Sync + 'static {
    /// Begin a validation run. The returned future resolves with `None`
    /// if valid, `Some(err)` if invalid.
    fn validate(&self, value: T) -> BoxValidationFuture;
}

impl<T, Fut, F> AsyncValidator<T> for F
where
    F: Fn(T) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Option<ValidationError>> + Send + 'static,
{
    fn validate(&self, value: T) -> BoxValidationFuture {
        Box::pin((self)(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closure_implements_validator() {
        let v = |x: &i32| {
            if *x < 0 {
                Some(ValidationError::new("negative", "must be non-negative"))
            } else {
                None
            }
        };
        let validator: Box<dyn Validator<i32>> = Box::new(v);
        assert!(validator.validate(&5).is_none());
        let err = validator.validate(&-1).expect("expected error");
        assert_eq!(err.code, "negative");
    }

    #[tokio::test]
    async fn closure_implements_async_validator() {
        fn check(x: i32) -> std::future::Ready<Option<ValidationError>> {
            std::future::ready(if x == 0 {
                Some(ValidationError::new("zero", "cannot be zero"))
            } else {
                None
            })
        }
        let validator: Box<dyn AsyncValidator<i32>> = Box::new(check);
        assert!(validator.validate(1).await.is_none());
        let err = validator.validate(0).await.expect("expected error");
        assert_eq!(err.code, "zero");
    }
}
