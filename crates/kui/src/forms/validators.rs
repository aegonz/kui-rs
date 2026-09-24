//! Built-in synchronous validators.
//!
//! Every function in [`Validators`] returns an opaque `impl
//! Validator<T>` so calling sites stay terse:
//!
//! ```ignore
//! ctrl.validator(Validators::min(0.0_f32))
//!     .validator(Validators::max(5.0_f32));
//! ```
//!
//! The set mirrors Angular Reactive Forms' built-ins (`required`,
//! `min`, `max`, `minLength`, `maxLength`, `pattern`, `email`) plus a
//! [`finite`](Validators::finite) check that rejects `NaN` / `±Infinity`
//! — needed because `f32::from_str` happily parses `"nan"` and `"inf"`.

use std::sync::Arc;

use regex_lite::Regex;

use super::error::{ValidationError, ValidationErrorParams};
use super::validator::Validator;

/// Namespace for built-in validator factories.
///
/// Marker struct; carries no state.
pub struct Validators;

impl Validators {
    /// Reject the default-constructed value of `T`.
    ///
    /// Useful for `FormControl<T>` where `T::default()` represents "no
    /// value" (e.g. `String::new()`, `Option::None`). For string fields
    /// that should also reject whitespace-only input, prefer
    /// [`required_str`](Self::required_str).
    pub fn required<T>() -> impl Validator<T>
    where
        T: Default + PartialEq + Send + Sync + 'static,
    {
        |value: &T| {
            if *value == T::default() {
                Some(ValidationError::new("required", "value is required"))
            } else {
                None
            }
        }
    }

    /// Reject empty or whitespace-only strings.
    pub fn required_str() -> impl Validator<String> {
        |value: &String| {
            if value.trim().is_empty() {
                Some(ValidationError::new("required", "value is required"))
            } else {
                None
            }
        }
    }

    /// Reject values strictly less than `min`.
    ///
    /// Equality is allowed; this mirrors Angular's
    /// `Validators.min(min)` (inclusive lower bound).
    pub fn min<T>(min: T) -> impl Validator<T>
    where
        T: PartialOrd + Copy + Into<f64> + Send + Sync + std::fmt::Display + 'static,
    {
        let min_f = min.into();
        move |value: &T| {
            if *value < min {
                Some(
                    ValidationError::new("min", format!("must be at least {min}")).with_params(
                        ValidationErrorParams {
                            min: Some(min_f),
                            actual: Some(value.to_string()),
                            ..ValidationErrorParams::default()
                        },
                    ),
                )
            } else {
                None
            }
        }
    }

    /// Reject values strictly greater than `max`.
    ///
    /// Equality is allowed; mirrors Angular's `Validators.max(max)`
    /// (inclusive upper bound).
    pub fn max<T>(max: T) -> impl Validator<T>
    where
        T: PartialOrd + Copy + Into<f64> + Send + Sync + std::fmt::Display + 'static,
    {
        let max_f = max.into();
        move |value: &T| {
            if *value > max {
                Some(
                    ValidationError::new("max", format!("must be at most {max}")).with_params(
                        ValidationErrorParams {
                            max: Some(max_f),
                            actual: Some(value.to_string()),
                            ..ValidationErrorParams::default()
                        },
                    ),
                )
            } else {
                None
            }
        }
    }

    /// Reject strings with fewer than `min` characters (by Unicode
    /// scalar count — the same metric `String::len` doesn't use).
    pub fn min_length(min: usize) -> impl Validator<String> {
        move |value: &String| {
            let len = value.chars().count();
            if len < min {
                Some(
                    ValidationError::new("min_length", format!("must be at least {min} chars"))
                        .with_params(ValidationErrorParams {
                            min_length: Some(min),
                            actual: Some(len.to_string()),
                            ..ValidationErrorParams::default()
                        }),
                )
            } else {
                None
            }
        }
    }

    /// Reject strings with more than `max` characters (by Unicode
    /// scalar count).
    pub fn max_length(max: usize) -> impl Validator<String> {
        move |value: &String| {
            let len = value.chars().count();
            if len > max {
                Some(
                    ValidationError::new("max_length", format!("must be at most {max} chars"))
                        .with_params(ValidationErrorParams {
                            max_length: Some(max),
                            actual: Some(len.to_string()),
                            ..ValidationErrorParams::default()
                        }),
                )
            } else {
                None
            }
        }
    }

    /// Reject strings that do not fully match `re`.
    ///
    /// The pattern is anchored automatically (`^…$`), matching Angular's
    /// `Validators.pattern` semantics. Compilation happens once at
    /// construction time.
    ///
    /// # Panics
    ///
    /// Panics if `re` is not a valid regex. Mirrors Angular's behaviour
    /// (a malformed pattern is a programmer error caught at build time).
    pub fn pattern(re: &str) -> impl Validator<String> {
        let anchored = if re.starts_with('^') || re.ends_with('$') {
            re.to_string()
        } else {
            format!("^(?:{re})$")
        };
        let compiled = Arc::new(Regex::new(&anchored).expect("Validators::pattern: invalid regex"));
        move |value: &String| {
            if compiled.is_match(value) {
                None
            } else {
                Some(
                    ValidationError::new("pattern", "value does not match pattern").with_params(
                        ValidationErrorParams {
                            actual: Some(value.clone()),
                            ..ValidationErrorParams::default()
                        },
                    ),
                )
            }
        }
    }

    /// Reject `f32` values that are `NaN` or `±Infinity`.
    pub fn finite_f32() -> impl Validator<f32> {
        |value: &f32| {
            if value.is_finite() {
                None
            } else {
                Some(
                    ValidationError::new("finite", "value must be a finite number").with_params(
                        ValidationErrorParams {
                            actual: Some(value.to_string()),
                            ..ValidationErrorParams::default()
                        },
                    ),
                )
            }
        }
    }

    /// Reject `f64` values that are `NaN` or `±Infinity`.
    pub fn finite_f64() -> impl Validator<f64> {
        |value: &f64| {
            if value.is_finite() {
                None
            } else {
                Some(
                    ValidationError::new("finite", "value must be a finite number").with_params(
                        ValidationErrorParams {
                            actual: Some(value.to_string()),
                            ..ValidationErrorParams::default()
                        },
                    ),
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_rejects_default() {
        let v = Validators::required::<String>();
        assert!(v.validate(&String::new()).is_some());
        assert!(v.validate(&"x".to_string()).is_none());

        let v = Validators::required::<i32>();
        assert!(v.validate(&0).is_some());
        assert!(v.validate(&5).is_none());
    }

    #[test]
    fn required_str_rejects_whitespace_only() {
        let v = Validators::required_str();
        assert!(v.validate(&String::new()).is_some());
        assert!(v.validate(&"   ".to_string()).is_some());
        assert!(v.validate(&"\t\n".to_string()).is_some());
        assert!(v.validate(&"hi".to_string()).is_none());
        assert!(v.validate(&"  hi  ".to_string()).is_none());
    }

    #[test]
    fn min_inclusive_with_payload() {
        let v = Validators::min(0.0_f32);
        assert!(v.validate(&0.0).is_none());
        assert!(v.validate(&0.5).is_none());
        let err = v.validate(&-0.1).expect("expected error");
        assert_eq!(err.code, "min");
        assert_eq!(err.params.min, Some(0.0));
        assert_eq!(err.params.actual.as_deref(), Some("-0.1"));
    }

    #[test]
    fn max_inclusive_with_payload() {
        let v = Validators::max(5.0_f32);
        assert!(v.validate(&5.0).is_none());
        assert!(v.validate(&4.5).is_none());
        let err = v.validate(&5.1).expect("expected error");
        assert_eq!(err.code, "max");
        assert_eq!(err.params.max, Some(5.0));
        assert_eq!(err.params.actual.as_deref(), Some("5.1"));
    }

    #[test]
    fn min_works_for_integer() {
        let v = Validators::min(1_i32);
        assert!(v.validate(&1).is_none());
        assert!(v.validate(&5).is_none());
        assert!(v.validate(&0).is_some());
    }

    #[test]
    fn min_length_counts_chars_not_bytes() {
        let v = Validators::min_length(3);
        assert!(v.validate(&"ab".to_string()).is_some());
        assert!(v.validate(&"abc".to_string()).is_none());
        // "héy" is 3 chars but more than 3 bytes
        assert!(v.validate(&"héy".to_string()).is_none());
    }

    #[test]
    fn max_length_counts_chars_not_bytes() {
        let v = Validators::max_length(3);
        assert!(v.validate(&"abcd".to_string()).is_some());
        assert!(v.validate(&"abc".to_string()).is_none());
    }

    #[test]
    fn pattern_anchors_full_string() {
        let v = Validators::pattern(r"\d+");
        assert!(v.validate(&"123".to_string()).is_none());
        // "12a" must fail — anchored full match.
        assert!(v.validate(&"12a".to_string()).is_some());
        assert!(v.validate(&"abc".to_string()).is_some());
        assert!(v.validate(&String::new()).is_some());
    }

    #[test]
    fn pattern_respects_explicit_anchors() {
        // If the user provides their own anchors, don't double-wrap.
        let v = Validators::pattern(r"^[a-z]+$");
        assert!(v.validate(&"abc".to_string()).is_none());
        assert!(v.validate(&"abc1".to_string()).is_some());
    }

    #[test]
    #[should_panic(expected = "invalid regex")]
    fn pattern_panics_on_invalid_regex() {
        let _ = Validators::pattern("[");
    }

    #[test]
    fn finite_f32_rejects_nan_and_infinities() {
        let v = Validators::finite_f32();
        assert!(v.validate(&0.0_f32).is_none());
        assert!(v.validate(&1.5_f32).is_none());
        assert!(v.validate(&f32::NAN).is_some());
        assert!(v.validate(&f32::INFINITY).is_some());
        assert!(v.validate(&f32::NEG_INFINITY).is_some());
    }

    #[test]
    fn finite_f64_rejects_nan_and_infinities() {
        let v = Validators::finite_f64();
        assert!(v.validate(&0.0_f64).is_none());
        assert!(v.validate(&f64::NAN).is_some());
        assert!(v.validate(&f64::INFINITY).is_some());
        assert!(v.validate(&f64::NEG_INFINITY).is_some());
    }
}
