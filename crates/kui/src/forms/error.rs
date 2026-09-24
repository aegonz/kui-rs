//! Validation error type used across the forms framework.
//!
//! A [`ValidationError`] carries a stable machine-readable code, a
//! human-readable message, and a strongly-typed payload of parameters
//! relevant to the failure (the offending value, the min/max bound that
//! was violated, etc.). The shape mirrors Angular Reactive Forms'
//! per-validator error keys with a richer typed payload.

/// Structured payload attached to a [`ValidationError`].
///
/// Each built-in validator fills in the fields relevant to its check
/// and leaves the rest as `None`. Custom validators are free to do the
/// same. UI code can read these fields to compose localized messages
/// without re-parsing `message`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ValidationErrorParams {
    /// Lower bound that was violated (numeric validators).
    pub min: Option<f64>,
    /// Upper bound that was violated (numeric validators).
    pub max: Option<f64>,
    /// Required minimum length (string-length validators).
    pub min_length: Option<usize>,
    /// Required maximum length (string-length validators).
    pub max_length: Option<usize>,
    /// Stringified offending value, when relevant.
    pub actual: Option<String>,
}

/// A single validation failure.
///
/// `code` is a stable machine-readable identifier (matches Angular's
/// per-validator error keys: `"required"`, `"min"`, `"max"`, `"pattern"`,
/// `"parse"`, …). Custom validators may use any `&'static str`.
#[derive(Debug, Clone, PartialEq)]
pub struct ValidationError {
    /// Stable machine-readable error key.
    pub code: &'static str,
    /// Default human-readable message, suitable for inline display.
    pub message: String,
    /// Structured payload (offending value, violated bounds, …).
    pub params: ValidationErrorParams,
}

impl ValidationError {
    /// Build a new error with the given code and message and an empty
    /// param payload. Use [`Self::with_params`] to attach payload data.
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            params: ValidationErrorParams::default(),
        }
    }

    /// Attach a structured payload to this error.
    #[must_use]
    pub fn with_params(mut self, params: ValidationErrorParams) -> Self {
        self.params = params;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_sets_code_and_message_and_empty_params() {
        let err = ValidationError::new("required", "value is required");
        assert_eq!(err.code, "required");
        assert_eq!(err.message, "value is required");
        assert_eq!(err.params, ValidationErrorParams::default());
    }

    #[test]
    fn with_params_attaches_payload() {
        let err = ValidationError::new("min", "below minimum").with_params(ValidationErrorParams {
            min: Some(0.5),
            actual: Some("0.1".into()),
            ..ValidationErrorParams::default()
        });
        assert_eq!(err.params.min, Some(0.5));
        assert_eq!(err.params.actual.as_deref(), Some("0.1"));
        assert_eq!(err.params.max, None);
    }

    #[test]
    fn error_is_clone_and_eq() {
        let err = ValidationError::new("parse", "not a number");
        let cloned = err.clone();
        assert_eq!(err, cloned);
    }
}
