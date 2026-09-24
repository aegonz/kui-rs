//! Errors and the JSON helpers shared by every schema document.

use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::SCHEMA_VERSION;

/// Appended to the version error of a document without `schema_version`.
///
/// The shared parse path does not know which baseline it reads, so the hint
/// names the re-capture command of both kinds.
const LEGACY_HINT: &str = " (a pre-schema document without schema_version; re-capture it with this build and KUI_PERFCHECK_CALIBRATION_ID set: a Criterion baseline with a full `cargo perfcheck --update-baseline`, an app baseline with `cargo perfcheck app --update-baseline --scene <scene> --mode <mode> --frames <frames> --app-baseline <path>`)";

/// Why a schema document was rejected or could not be written.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// The JSON does not match the schema: invalid JSON, a missing or
    /// unknown field, a wrong type, or a `schema_version` that is not a
    /// positive integer.
    #[error("malformed {document}: {message}")]
    Malformed {
        /// Document kind, for example `app report`.
        document: &'static str,
        /// The parser's message.
        message: String,
    },
    /// The document declares a schema version this build does not read.
    #[error("{document} has schema_version {found}; this build reads {expected}{hint}")]
    Version {
        /// Document kind.
        document: &'static str,
        /// The declared version; 0 only when the field is absent (a declared
        /// `schema_version: 0` is `Malformed`).
        found: u32,
        /// The version this build reads.
        expected: u32,
        /// Extra guidance; empty unless the document is legacy.
        hint: &'static str,
    },
    /// The document parsed but breaks an invariant.
    #[error("invalid {document}: {field}: {message}")]
    Invalid {
        /// Document kind.
        document: &'static str,
        /// Dotted path of the offending field.
        field: String,
        /// What is wrong.
        message: String,
    },
    /// Reading or writing a file failed.
    #[error("{path}: {message}")]
    Io {
        /// The file.
        path: String,
        /// The error text.
        message: String,
    },
}

impl SchemaError {
    /// An `Invalid` error for `field` of `document`.
    pub fn invalid(
        document: &'static str,
        field: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        Self::Invalid {
            document,
            field: field.into(),
            message: message.into(),
        }
    }

    /// True for a pre-schema document (no `schema_version` field).
    ///
    /// Only `check_schema_version` reports `found: 0`, and only for an absent
    /// field; a declared `schema_version: 0` is `Malformed`, not legacy.
    pub const fn is_legacy(&self) -> bool {
        matches!(self, Self::Version { found: 0, .. })
    }
}

/// Parse `json` into a JSON object value.
pub(crate) fn parse_json_value(json: &str, document: &'static str) -> Result<Value, SchemaError> {
    let value: Value = serde_json::from_str(json).map_err(|error| SchemaError::Malformed {
        document,
        message: error.to_string(),
    })?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(SchemaError::Malformed {
            document,
            message: "the document must be a JSON object".to_owned(),
        })
    }
}

/// Require `schema_version == SCHEMA_VERSION` on a document object.
///
/// An absent field is a legacy (pre-schema) document. A declared value must
/// be an unsigned integer that `require_schema_version` accepts.
pub(crate) fn check_schema_version(
    value: &Value,
    document: &'static str,
) -> Result<(), SchemaError> {
    let Some(raw) = value.get("schema_version") else {
        return Err(SchemaError::Version {
            document,
            found: 0,
            expected: SCHEMA_VERSION,
            hint: LEGACY_HINT,
        });
    };
    let Some(found) = raw.as_u64() else {
        return Err(SchemaError::Malformed {
            document,
            message: format!("schema_version must be an unsigned integer, got {raw}"),
        });
    };
    require_schema_version(u32::try_from(found).unwrap_or(u32::MAX), document)
}

/// Require a declared schema version to be `SCHEMA_VERSION`.
///
/// Versions start at 1, so a declared 0 is `Malformed`: it must never read as
/// the `Version { found: 0 }` that marks an absent field (`is_legacy`).
/// Any other version is `Version` without the legacy hint.
pub(crate) fn require_schema_version(
    found: u32,
    document: &'static str,
) -> Result<(), SchemaError> {
    if found == SCHEMA_VERSION {
        Ok(())
    } else if found == 0 {
        Err(SchemaError::Malformed {
            document,
            message: "schema_version 0 is not a schema version; versions start at 1".to_owned(),
        })
    } else {
        Err(SchemaError::Version {
            document,
            found,
            expected: SCHEMA_VERSION,
            hint: "",
        })
    }
}

/// Deserialize a version-checked document from its original text.
///
/// Deserializing the text rather than the checked `Value` lets serde reject
/// a repeated struct field (`duplicate field`); a `Value` keeps only the last
/// occurrence. Repeated keys of a map field, such as bench IDs, still keep
/// the last occurrence.
pub(crate) fn from_json_str<T: DeserializeOwned>(
    json: &str,
    document: &'static str,
) -> Result<T, SchemaError> {
    serde_json::from_str(json).map_err(|error| SchemaError::Malformed {
        document,
        message: error.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const DOCUMENT: &str = "test document";

    #[test]
    fn a_missing_schema_version_is_legacy() {
        let error = check_schema_version(&json!({}), DOCUMENT).unwrap_err();
        assert!(error.is_legacy(), "{error}");
        assert!(error.to_string().contains("pre-schema"), "{error}");
    }

    #[test]
    fn the_legacy_hint_names_the_command_for_each_baseline_kind() {
        let message = check_schema_version(&json!({}), DOCUMENT)
            .unwrap_err()
            .to_string();
        assert!(
            message.contains("a full `cargo perfcheck --update-baseline`"),
            "Criterion baselines: {message}"
        );
        assert!(
            message.contains("`cargo perfcheck app --update-baseline"),
            "app baselines: {message}"
        );
        assert!(message.contains(crate::CALIBRATION_ID_ENV), "{message}");
    }

    #[test]
    fn an_explicit_schema_version_zero_is_malformed_not_legacy() {
        let error = check_schema_version(&json!({"schema_version": 0}), DOCUMENT).unwrap_err();
        assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");
        assert!(!error.is_legacy(), "{error}");
        let error = require_schema_version(0, DOCUMENT).unwrap_err();
        assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");
        assert!(!error.is_legacy(), "{error}");
    }

    #[test]
    fn another_version_is_unsupported_without_the_legacy_hint() {
        for (raw, expected) in [(json!(2), 2), (json!(1_u64 << 40), u32::MAX)] {
            let error =
                check_schema_version(&json!({"schema_version": raw}), DOCUMENT).unwrap_err();
            assert!(
                matches!(error, SchemaError::Version { found, hint: "", .. } if found == expected),
                "{error}"
            );
            assert!(!error.is_legacy(), "{error}");
        }
    }

    #[test]
    fn a_non_integer_schema_version_is_malformed() {
        for raw in [json!("1"), json!(-1), json!(1.0), json!(null)] {
            let error =
                check_schema_version(&json!({"schema_version": raw}), DOCUMENT).unwrap_err();
            assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");
            assert!(!error.is_legacy(), "{error}");
        }
    }

    #[test]
    fn the_current_schema_version_passes() {
        check_schema_version(&json!({"schema_version": SCHEMA_VERSION}), DOCUMENT).unwrap();
        require_schema_version(SCHEMA_VERSION, DOCUMENT).unwrap();
    }

    #[test]
    fn a_document_must_be_a_json_object() {
        for json in ["[1]", "1", "{"] {
            let error = parse_json_value(json, DOCUMENT).unwrap_err();
            assert!(matches!(error, SchemaError::Malformed { .. }), "{error}");
        }
        assert!(parse_json_value("{}", DOCUMENT).unwrap().is_object());
    }
}
