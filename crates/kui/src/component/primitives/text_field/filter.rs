//! Content filtering for [`TextField`](super::TextField) input.
//!
//! A filter is evaluated against the *prospective* field value — the text
//! that would result if an edit were applied — rather than the single
//! typed character. Validating the whole candidate string is what lets
//! multi-character constraints ("at most one decimal point") hold and
//! makes pasted / IME-committed runs validate as a unit.

/// Restricts which values a [`TextField`](super::TextField) accepts on
/// insert.
///
/// The default, [`InputFilter::Unrestricted`], preserves the field's
/// historical behaviour (any non-control text is accepted). The numeric
/// variants are *non-negative* and deliberately permit the partial states
/// a user types through — an empty field, a lone leading `.`, a trailing
/// `.` — so typing is never blocked mid-number. Callers parse and clamp
/// the committed string themselves (e.g. on blur / submit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InputFilter {
    /// Accept any non-control text. The field default.
    #[default]
    Unrestricted,
    /// Accept ASCII digits and at most one decimal point
    /// (`^[0-9]*\.?[0-9]*$`).
    Decimal,
    /// Accept ASCII digits only (`^[0-9]*$`).
    Integer,
}

impl InputFilter {
    /// Whether `candidate` — the full prospective field value after an
    /// edit — satisfies this filter.
    #[must_use]
    pub fn accepts(self, candidate: &str) -> bool {
        match self {
            InputFilter::Unrestricted => true,
            // Non-ASCII bytes (multibyte chars) fail `is_ascii_digit`,
            // so byte iteration rejects them without a char decode.
            InputFilter::Integer => candidate.bytes().all(|b| b.is_ascii_digit()),
            InputFilter::Decimal => {
                let mut seen_dot = false;
                for byte in candidate.bytes() {
                    match byte {
                        b'0'..=b'9' => {}
                        b'.' if !seen_dot => seen_dot = true,
                        _ => return false,
                    }
                }
                true
            }
        }
    }
}
