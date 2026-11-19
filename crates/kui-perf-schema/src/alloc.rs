//! Exact allocation totals and the `[alloc-totals]` bench record (QA-03).
//!
//! Benches report integer totals over a fixed sample plus its iteration
//! count. Rates compare by cross-multiplying in `u128`, which cannot
//! overflow for `u64` operands, so one extra allocation in a 128-iteration
//! sample is a detectable regression.

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

use crate::error::SchemaError;

/// Prefix of the exact allocation record a bench prints on stderr.
pub const ALLOC_TOTALS_PREFIX: &str = "[alloc-totals]";

/// Prefix of the pre-schema decimal record. Parsing one is an error.
pub const LEGACY_ALLOC_BUDGET_PREFIX: &str = "[alloc-budget]";

const DOCUMENT: &str = "alloc-totals record";

/// Allocation counters summed over `iters` iterations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AllocTotals {
    /// Iterations the totals cover; at least 1.
    pub iters: u64,
    /// Successful allocations.
    pub allocs: u64,
    /// Deallocations.
    pub deallocs: u64,
    /// Bytes requested by allocations.
    pub alloc_bytes: u64,
    /// Bytes returned by deallocations.
    pub dealloc_bytes: u64,
}

/// One counter of `AllocTotals`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AllocCounter {
    /// `allocs`.
    Allocs,
    /// `deallocs`.
    Deallocs,
    /// `alloc_bytes`.
    AllocBytes,
    /// `dealloc_bytes`.
    DeallocBytes,
}

impl AllocCounter {
    /// Every counter, in record order.
    pub const ALL: [Self; 4] = [
        Self::Allocs,
        Self::Deallocs,
        Self::AllocBytes,
        Self::DeallocBytes,
    ];

    /// The counter's field name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Allocs => "allocs",
            Self::Deallocs => "deallocs",
            Self::AllocBytes => "alloc_bytes",
            Self::DeallocBytes => "dealloc_bytes",
        }
    }

    /// Whether the counter counts bytes (`alloc_bytes`, `dealloc_bytes`)
    /// rather than calls.
    pub const fn is_bytes(self) -> bool {
        matches!(self, Self::AllocBytes | Self::DeallocBytes)
    }

    /// This counter's total in `totals`.
    pub const fn total(self, totals: &AllocTotals) -> u64 {
        match self {
            Self::Allocs => totals.allocs,
            Self::Deallocs => totals.deallocs,
            Self::AllocBytes => totals.alloc_bytes,
            Self::DeallocBytes => totals.dealloc_bytes,
        }
    }
}

impl AllocTotals {
    /// Reject a zero iteration count.
    pub fn validate(&self, document: &'static str, field: &str) -> Result<(), SchemaError> {
        if self.iters == 0 {
            return Err(SchemaError::invalid(
                document,
                field,
                "iters must be at least 1",
            ));
        }
        Ok(())
    }

    /// `counter` per iteration, for display only; gates use `compare_rate`.
    pub fn per_iter(&self, counter: AllocCounter) -> f64 {
        counter.total(self) as f64 / self.iters as f64
    }

    /// Compare this capture's rate of `counter` with `baseline`'s, exactly.
    pub fn compare_rate(&self, baseline: &Self, counter: AllocCounter) -> Ordering {
        compare_rates(
            counter.total(self),
            self.iters,
            counter.total(baseline),
            baseline.iters,
        )
    }
}

/// Compare `current_total / current_iters` with `baseline_total / baseline_iters`.
///
/// Exact: the product of two `u64` values always fits in `u128`.
///
/// Both iteration counts must be at least 1, as `AllocTotals::validate`
/// requires. A zero count is a caller bug: it makes the comparison
/// meaningless, and debug builds panic on it.
pub fn compare_rates(
    current_total: u64,
    current_iters: u64,
    baseline_total: u64,
    baseline_iters: u64,
) -> Ordering {
    debug_assert!(
        current_iters >= 1 && baseline_iters >= 1,
        "compare_rates needs at least one iteration on each side \
         (current {current_iters}, baseline {baseline_iters})"
    );
    (u128::from(current_total) * u128::from(baseline_iters))
        .cmp(&(u128::from(baseline_total) * u128::from(current_iters)))
}

/// The stderr record a bench prints for `id`.
///
/// `parse_alloc_totals_line` reads the ID back only if it contains no `": "`
/// (the ID ends at the first one), no newline (a record is one line), and no
/// leading or trailing whitespace (the parser trims it). Criterion IDs meet
/// all three; this function does not check them.
pub fn format_alloc_totals_line(id: &str, totals: &AllocTotals) -> String {
    format!(
        "{ALLOC_TOTALS_PREFIX} {id}: iters={} allocs={} deallocs={} alloc_bytes={} dealloc_bytes={}",
        totals.iters, totals.allocs, totals.deallocs, totals.alloc_bytes, totals.dealloc_bytes,
    )
}

/// Parse one stderr line.
///
/// `Ok(None)` for a line that is not an allocation record. An error for a
/// record that is malformed, incomplete, repeats a key, or uses the legacy
/// decimal format.
pub fn parse_alloc_totals_line(line: &str) -> Result<Option<(String, AllocTotals)>, SchemaError> {
    let trimmed = line.trim();
    if trimmed.starts_with(LEGACY_ALLOC_BUDGET_PREFIX) {
        return Err(SchemaError::invalid(
            DOCUMENT,
            trimmed,
            "legacy decimal [alloc-budget] record; rebuild the benches so they print exact [alloc-totals] records",
        ));
    }
    let Some(body) = trimmed.strip_prefix(ALLOC_TOTALS_PREFIX) else {
        return Ok(None);
    };
    let Some((id, fields)) = body.trim_start().split_once(": ") else {
        return Err(SchemaError::invalid(
            DOCUMENT,
            trimmed,
            "expected `<id>: key=value ...`",
        ));
    };
    let id = id.trim();
    if id.is_empty() {
        return Err(SchemaError::invalid(
            DOCUMENT,
            trimmed,
            "empty benchmark id",
        ));
    }
    let mut slots: [Option<u64>; 5] = [None; 5];
    for token in fields.split_whitespace() {
        let Some((key, value)) = token.split_once('=') else {
            return Err(SchemaError::invalid(
                DOCUMENT,
                trimmed,
                format!("token {token:?} is not key=value"),
            ));
        };
        let index = match key {
            "iters" => 0,
            "allocs" => 1,
            "deallocs" => 2,
            "alloc_bytes" => 3,
            "dealloc_bytes" => 4,
            _ => {
                return Err(SchemaError::invalid(
                    DOCUMENT,
                    trimmed,
                    format!("unknown key {key:?}"),
                ));
            }
        };
        let Ok(parsed) = value.parse::<u64>() else {
            return Err(SchemaError::invalid(
                DOCUMENT,
                trimmed,
                format!("{key}={value} is not an unsigned integer"),
            ));
        };
        if slots[index].replace(parsed).is_some() {
            return Err(SchemaError::invalid(
                DOCUMENT,
                trimmed,
                format!("duplicate key {key:?}"),
            ));
        }
    }
    let [
        Some(iters),
        Some(allocs),
        Some(deallocs),
        Some(alloc_bytes),
        Some(dealloc_bytes),
    ] = slots
    else {
        return Err(SchemaError::invalid(
            DOCUMENT,
            trimmed,
            "a record needs iters, allocs, deallocs, alloc_bytes and dealloc_bytes",
        ));
    };
    let totals = AllocTotals {
        iters,
        allocs,
        deallocs,
        alloc_bytes,
        dealloc_bytes,
    };
    totals.validate(DOCUMENT, trimmed)?;
    Ok(Some((id.to_owned(), totals)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn totals(allocs: u64, iters: u64) -> AllocTotals {
        AllocTotals {
            iters,
            allocs,
            deallocs: allocs,
            alloc_bytes: allocs * 16,
            dealloc_bytes: allocs * 16,
        }
    }

    #[test]
    fn a_record_round_trips() {
        let original = totals(16, 128);
        let line = format_alloc_totals_line("frame_steady_state/table/vertical_scroll", &original);
        assert_eq!(
            line,
            "[alloc-totals] frame_steady_state/table/vertical_scroll: iters=128 allocs=16 \
             deallocs=16 alloc_bytes=256 dealloc_bytes=256"
        );
        assert_eq!(
            parse_alloc_totals_line(&line).unwrap(),
            Some((
                "frame_steady_state/table/vertical_scroll".to_owned(),
                original
            ))
        );
    }

    #[test]
    fn ids_the_record_cannot_represent_do_not_round_trip() {
        let original = totals(16, 128);
        for id in ["a: b", " padded", "padded ", "two\nlines"] {
            // Readers split a bench's stderr into lines, as perfcheck does.
            let text = format_alloc_totals_line(id, &original);
            let parsed: Vec<String> = text
                .lines()
                .filter_map(|line| parse_alloc_totals_line(line).ok().flatten())
                .map(|(parsed, _)| parsed)
                .collect();
            assert!(!parsed.iter().any(|parsed| parsed == id), "{id:?}");
        }
    }

    #[test]
    fn other_lines_are_ignored() {
        for line in [
            "test keyed_list_churn/window/50 ... bench:        2650 ns/iter (+/- 6)",
            "   Compiling kui v0.31.1",
            "",
        ] {
            assert_eq!(parse_alloc_totals_line(line).unwrap(), None, "{line:?}");
        }
    }

    #[test]
    fn the_legacy_decimal_record_is_rejected() {
        let error = parse_alloc_totals_line(
            "[alloc-budget] x: allocs/iter=0.125 deallocs/iter=0.125 \
             alloc_bytes/iter=1 dealloc_bytes/iter=1 (over 128 iterations)",
        )
        .unwrap_err();
        assert!(error.to_string().contains("legacy"), "{error}");
    }

    #[test]
    fn malformed_records_are_rejected() {
        for line in [
            "[alloc-totals] x: iters=128 allocs=0.125 deallocs=0 alloc_bytes=0 dealloc_bytes=0",
            "[alloc-totals] x: iters=128 allocs=1 deallocs=1 alloc_bytes=16",
            "[alloc-totals] x: iters=128 allocs=1 allocs=1 deallocs=1 alloc_bytes=16 dealloc_bytes=16",
            "[alloc-totals] x: iters=128 allocs=1 deallocs=1 alloc_bytes=16 dealloc_bytes=16 frees=1",
            "[alloc-totals] x: iters=0 allocs=1 deallocs=1 alloc_bytes=16 dealloc_bytes=16",
            "[alloc-totals] x iters=128 allocs=1 deallocs=1 alloc_bytes=16 dealloc_bytes=16",
            "[alloc-totals] : iters=128 allocs=1 deallocs=1 alloc_bytes=16 dealloc_bytes=16",
        ] {
            assert!(
                parse_alloc_totals_line(line).is_err(),
                "{line:?} must be rejected"
            );
        }
    }

    #[test]
    fn one_extra_allocation_in_128_iterations_is_greater() {
        assert_eq!(compare_rates(1, 128, 0, 128), Ordering::Greater);
        assert_eq!(compare_rates(1_296, 128, 1_280, 128), Ordering::Greater);
    }

    #[test]
    fn equal_rates_with_different_sample_sizes_compare_equal() {
        assert_eq!(compare_rates(16, 128, 8, 64), Ordering::Equal);
        assert_eq!(compare_rates(8, 64, 17, 128), Ordering::Less);
    }

    #[test]
    fn extreme_values_cannot_overflow() {
        assert_eq!(
            compare_rates(u64::MAX, u64::MAX, u64::MAX, u64::MAX),
            Ordering::Equal
        );
        assert_eq!(
            compare_rates(u64::MAX, 1, u64::MAX - 1, 1),
            Ordering::Greater
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "at least one iteration")]
    fn a_zero_iteration_count_is_a_caller_bug() {
        let _ = compare_rates(1, 0, 1, 128);
    }

    #[test]
    fn compare_rate_checks_each_counter() {
        let baseline = totals(10, 128);
        let current = AllocTotals {
            alloc_bytes: baseline.alloc_bytes + 1,
            ..baseline
        };
        assert_eq!(
            current.compare_rate(&baseline, AllocCounter::Allocs),
            Ordering::Equal
        );
        assert_eq!(
            current.compare_rate(&baseline, AllocCounter::AllocBytes),
            Ordering::Greater
        );
        assert_eq!(AllocCounter::AllocBytes.name(), "alloc_bytes");
        assert_eq!(AllocCounter::ALL.len(), 4);
    }

    #[test]
    fn per_iter_is_for_display() {
        assert_eq!(totals(16, 128).per_iter(AllocCounter::Allocs), 0.125);
    }

    #[test]
    fn zero_iterations_are_invalid() {
        assert!(totals(1, 0).validate("test", "alloc").is_err());
        totals(0, 1)
            .validate("test", "alloc")
            .expect("zero allocations are valid");
    }
}
