//! Date ranges in the user's format (design note §3.6): interval
//! patterns recovered once from the OS's three sample pairs per skeleton
//! (`yMMMd`, `yMd`, `MMMd`), verified by byte-exact round-trip, and an
//! allocation-free `{start} – {end}` fallback everywhere else.

use super::civil::{CivilDate, CivilDateTime};
use super::forms::{DATE_TEXT_MAX, DateText, write, write_digits, year_of_era};
use super::pattern::{self, Names, OPS_MAX, Op, Width, month_list};
use super::{DateForm, Widest, date, in_digits, iso_date, widest_output};
use crate::facts::{Fallbacks, Locale, Span};
use crate::figure::DigitSystem;
use crate::raw::RawFacts;
use crate::samples::{Civil, RANGE_SKELETONS, RANGES};

/// The three interval skeletons (`yMMMd`, `yMd`, `MMMd`).
pub(super) const SKELETONS: usize = 3;

/// The most ops one recovered interval arm holds.
const RANGE_OPS_MAX: usize = 24;

/// The separator written by the `{start} – {end}` fallback.
const FALLBACK_SEP: &str = " \u{2013} ";

/// One step of a recovered interval pattern. 4 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum RangeOp {
    /// Start (`end == false`) or end (`end == true`) year: `digits == 2`
    /// writes its last two digits (`year_of_era % 100`), any other count is
    /// the fewest digits written.
    Year { end: bool, digits: u8 },
    /// Start or end numeric month, padded to `digits`.
    Month { end: bool, digits: u8 },
    /// Start or end month name in its width and standalone form.
    MonthName {
        end: bool,
        width: Width,
        standalone: bool,
    },
    /// Start or end day of the month, padded to `digits`.
    Day { end: bool, digits: u8 },
    /// Literal text: its start and length in the locale's text arena.
    Literal(u16, u8),
}

const _: () = assert!(size_of::<RangeOp>() == 4);

/// A locale's recovered interval patterns, stored inside [`Dates`](super::Dates).
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct Ranges {
    /// All recovered arms' ops, packed into one slice.
    ops: Box<[RangeOp]>,
    /// Per skeleton (`0 = yMMMd`, `1 = yMd`, `2 = MMMd`), per arm
    /// (`0 = same_month`, `1 = same_year`, `2 = diff_year`): `(start, len)`
    /// in `ops`. All three lengths are non-zero iff the skeleton recovered.
    arms: [[(u16, u8); 3]; SKELETONS],
    /// Per skeleton: `(start, len)` in `Dates::ops` of the compiled
    /// single-date template (`tpl.yMMMd`, `tpl.yMd`, `tpl.MMMd`) used when
    /// `a == b`. Non-zero iff the skeleton recovered and its template
    /// compiled; a recovered skeleton without one keeps its arms, and a
    /// same-day range in it writes [`date`]'s own text for the form.
    single: [(u16, u8); SKELETONS],
}

impl Ranges {
    /// Whether skeleton `slot` recovered: its three arms, whether or not
    /// its single-date template compiled ([`Self::single`]).
    const fn has(&self, slot: usize) -> bool {
        self.arms[slot][0].1 > 0 && self.arms[slot][1].1 > 0 && self.arms[slot][2].1 > 0
    }

    /// Arm `arm` (`0..3`) of recovered skeleton `slot`.
    fn arm(&self, slot: usize, arm: usize) -> &[RangeOp] {
        let (start, len) = self.arms[slot][arm];
        let start = usize::from(start);
        self.ops
            .get(start..start + usize::from(len))
            .unwrap_or_default()
    }

    /// The `(start, len)` in `Dates::ops` of skeleton `slot`'s single-date
    /// template.
    pub(super) const fn single(&self, slot: usize) -> (u16, u8) {
        self.single[slot]
    }
}

/// The skeleton slot (`0 = yMMMd`, `1 = yMd`, `2 = MMMd`) for `form`, if any.
const fn skeleton_slot(form: DateForm) -> Option<usize> {
    match form {
        DateForm::Medium => Some(0),
        DateForm::Numeric => Some(1),
        DateForm::MonthDay => Some(2),
        _ => None,
    }
}

/// An unplaced recovery step (literals held as slices into the sample string
/// until the skeleton passes round-trip verification).
#[derive(Clone, Copy)]
enum RawOp<'a> {
    Year {
        end: bool,
        digits: u8,
    },
    Month {
        end: bool,
        digits: u8,
    },
    MonthName {
        end: bool,
        width: Width,
        standalone: bool,
    },
    Day {
        end: bool,
        digits: u8,
    },
    Literal(&'a str),
}

/// Candidate token matched against a sample string during recovery.
struct Token<'a> {
    text: String,
    op: RawOp<'a>,
    numeric: bool,
}

/// Derives the three interval skeletons from `raw.ranges`, appending each
/// recovered skeleton's single-date template ops to `date_ops` and placing
/// deduplicated literals through `push`.
#[allow(clippy::too_many_arguments)]
pub(super) fn derive<'r>(
    raw: &'r RawFacts,
    names: Names,
    widest: &Widest,
    digits: DigitSystem,
    digits_fallback: bool,
    force: Fallbacks,
    date_ops: &mut Vec<Op>,
    push: &mut impl FnMut(&str) -> Span,
) -> (Ranges, Fallbacks) {
    if force.contains(Fallbacks::RANGES) {
        return (Ranges::default(), Fallbacks::RANGES);
    }
    if raw.ranges.is_empty() {
        return (Ranges::default(), Fallbacks::NONE);
    }
    if digits_fallback {
        return (Ranges::default(), Fallbacks::RANGES);
    }

    let mut ops = Vec::new();
    let mut arms = [[(0_u16, 0_u8); 3]; SKELETONS];
    let mut single = [(0_u16, 0_u8); SKELETONS];
    let mut placed_lits: Vec<(&'r str, Span)> = Vec::new();
    let mut any_failed = false;

    for (slot, &skeleton) in RANGE_SKELETONS.iter().enumerate() {
        let Some(samples) = raw
            .ranges
            .iter()
            .find(|(k, _)| k == skeleton)
            .map(|(_, v)| v.as_slice())
            .filter(|s| s.len() == 3 && s.iter().all(|x| !x.is_empty()))
        else {
            any_failed = true;
            continue;
        };

        let Some(recovered) = recover_skeleton(skeleton, samples, raw, names, widest, digits)
        else {
            any_failed = true;
            continue;
        };

        let Some(placed_arms) = place_arms(&recovered, &mut placed_lits, push) else {
            any_failed = true;
            continue;
        };
        let Some(starts) = arm_starts(ops.len(), &placed_arms) else {
            any_failed = true;
            continue;
        };
        // A template that is missing or does not compile leaves the arms in
        // use: they are verified, and a same-day range is one date, which
        // `date` writes in the form. Its text can differ from the OS's (a
        // two-digit year for `tpl.yMd`'s four), so it is reported; but
        // `tpl.MMMd` is the month-and-day form's own pattern, whose
        // fallback the locale reports as that form's.
        match compile_single_template(raw, skeleton, names, widest, date_ops, push) {
            Some(span) => single[slot] = span,
            None => any_failed |= skeleton != "MMMd",
        }
        for (k, arm) in placed_arms.into_iter().enumerate() {
            arms[slot][k] = (starts[k], arm.len() as u8);
            ops.extend_from_slice(&arm);
        }
    }

    let taken = if any_failed {
        Fallbacks::RANGES
    } else {
        Fallbacks::NONE
    };
    (
        Ranges {
            ops: ops.into_boxed_slice(),
            arms,
            single,
        },
        taken,
    )
}

/// Places all deduplicated literals for a skeleton's three arms into the text
/// arena, converting `RawOp` to packed `RangeOp`.
fn place_arms<'r>(
    recovered: &[Vec<RawOp<'r>>; 3],
    placed_lits: &mut Vec<(&'r str, Span)>,
    push: &mut impl FnMut(&str) -> Span,
) -> Option<[Vec<RangeOp>; 3]> {
    let mut placed_arms: [Vec<RangeOp>; 3] = Default::default();
    for (k, raw_ops) in recovered.iter().enumerate() {
        let mut placed = Vec::with_capacity(raw_ops.len());
        for &op in raw_ops {
            let r = match op {
                RawOp::Year { end, digits } => RangeOp::Year { end, digits },
                RawOp::Month { end, digits } => RangeOp::Month { end, digits },
                RawOp::MonthName {
                    end,
                    width,
                    standalone,
                } => RangeOp::MonthName {
                    end,
                    width,
                    standalone,
                },
                RawOp::Day { end, digits } => RangeOp::Day { end, digits },
                RawOp::Literal(lit) => {
                    let span =
                        if let Some(&(_, span)) = placed_lits.iter().find(|&&(t, _)| t == lit) {
                            span
                        } else {
                            let span = push(lit);
                            if usize::from(span.len) != lit.len() {
                                return None;
                            }
                            placed_lits.push((lit, span));
                            span
                        };
                    let len = u8::try_from(span.len).ok()?;
                    RangeOp::Literal(span.start, len)
                }
            };
            placed.push(r);
        }
        placed_arms[k] = placed;
    }
    Some(placed_arms)
}

/// Computes `u16` start offsets in the shared `RangeOp` table for three arms.
fn arm_starts(base: usize, placed_arms: &[Vec<RangeOp>; 3]) -> Option<[u16; 3]> {
    let mut total = base;
    let mut starts = [0_u16; 3];
    for (k, arm) in placed_arms.iter().enumerate() {
        starts[k] = u16::try_from(total).ok()?;
        total += arm.len();
    }
    Some(starts)
}

/// Compiles `tpl.<skeleton>` for same-day ranges (`a == b`) when present and
/// valid; returns `None` when the template is missing or did not compile
/// cleanly, so `a == b` delegates to `date(a, form, loc)` while the
/// skeleton's arms stay in use.
fn compile_single_template(
    raw: &RawFacts,
    skeleton: &str,
    names: Names,
    widest: &Widest,
    date_ops: &mut Vec<Op>,
    push: &mut impl FnMut(&str) -> Span,
) -> Option<(u16, u8)> {
    let tpl_key = format!("tpl.{skeleton}");
    let tpl_pat = raw
        .patterns
        .iter()
        .find(|(k, _)| k == &tpl_key)
        .map_or("", |(_, p)| p.as_str());
    let single_ok = {
        let mut tmp_len = 0_usize;
        let mut tmp_push = |s: &str| {
            let start = tmp_len;
            tmp_len += s.len();
            if u16::try_from(start + s.len()).is_ok() {
                Span::new(start, s.len())
            } else {
                Span::default()
            }
        };
        matches!(
            pattern::compile(tpl_pat, names, &mut tmp_push),
            Ok((compiled, fb))
                if fb.is_empty() && widest_output(compiled.ops(), widest) <= DATE_TEXT_MAX
        )
    };
    if !single_ok {
        return None;
    }
    let single_start = u16::try_from(date_ops.len()).ok()?;
    let (compiled_single, _) = pattern::compile(tpl_pat, names, push).ok()?;
    let single_ops = compiled_single.ops();
    let len = u8::try_from(single_ops.len()).ok()?;
    date_ops.extend_from_slice(single_ops);
    Some((single_start, len))
}

/// Recovers all three arms of `skeleton` jointly using one consistent month
/// list (or numeric months only), verifying structural invariants, worst-case
/// output width, and byte-exact round-trip on all three training samples.
fn recover_skeleton<'a>(
    skeleton: &str,
    samples: &'a [String],
    raw: &RawFacts,
    names: Names,
    widest: &Widest,
    digits: DigitSystem,
) -> Option<[Vec<RawOp<'a>>; 3]> {
    let candidates: &[Option<(Width, bool)>] = if skeleton == "yMd" {
        &[
            None,
            Some((Width::Short, false)),
            Some((Width::Wide, false)),
            Some((Width::Short, true)),
            Some((Width::Wide, true)),
        ]
    } else {
        &[
            Some((Width::Short, false)),
            Some((Width::Wide, false)),
            Some((Width::Short, true)),
            Some((Width::Wide, true)),
            None,
        ]
    };

    for &month_choice in candidates {
        if let Some((width, standalone)) = month_choice
            && !names.months[month_list(width, standalone)]
        {
            continue;
        }
        let mut recovered: [Vec<RawOp<'a>>; 3] = Default::default();
        let mut all_ok = true;
        for k in 0..3 {
            let (a, b) = RANGES[k];
            let Some(ops) = recover_arm(
                skeleton,
                k,
                &samples[k],
                a,
                b,
                month_choice,
                raw,
                widest,
                digits,
            ) else {
                all_ok = false;
                break;
            };
            recovered[k] = ops;
        }
        if all_ok {
            return Some(recovered);
        }
    }
    None
}

/// Recovers one arm (`arm_index`: 0 = same month, 1 = same year, 2 = diff year)
/// from `sample` for `(start, end)` and checks structural invariants, worst-case
/// width, and byte-exact round-trip.
#[allow(clippy::too_many_arguments)]
fn recover_arm<'a>(
    skeleton: &str,
    arm_index: usize,
    sample: &'a str,
    start: Civil,
    end: Civil,
    month_choice: Option<(Width, bool)>,
    raw: &RawFacts,
    widest: &Widest,
    digits: DigitSystem,
) -> Option<Vec<RawOp<'a>>> {
    let tokens = arm_tokens(arm_index, sample, start, end, month_choice, raw, digits)?;
    let ops = tokenize_arm(sample, &tokens, digits.zero());
    verify_arm(
        skeleton, arm_index, sample, start, end, &ops, raw, widest, digits,
    )?;
    Some(ops)
}

/// Builds the sorted candidate token table for one training sample.
fn arm_tokens<'a>(
    arm_index: usize,
    sample: &'a str,
    start: Civil,
    end: Civil,
    month_choice: Option<(Width, bool)>,
    raw: &RawFacts,
    digits: DigitSystem,
) -> Option<Vec<Token<'a>>> {
    let num_str = |value: u32, fewest: u8| -> String {
        let mut tmp = DateText::EMPTY;
        write_digits(value, fewest, digits, &mut tmp);
        tmp.as_str().to_owned()
    };
    let mut tokens: Vec<Token<'a>> = Vec::with_capacity(20);

    // Full years (`y`, fewest = 1, matching `forms.rs` for BC and < 1000
    // years), falling back to 2-digit (`yy`) only if the 4-digit sample year
    // does not appear.
    let y4a = num_str(start.year as u32, 4);
    let y4b = num_str(end.year as u32, 4);
    let has_y4 = sample.contains(&y4a) || (start.year != end.year && sample.contains(&y4b));
    if has_y4 {
        tokens.push(Token {
            text: y4a,
            op: RawOp::Year {
                end: false,
                digits: 1,
            },
            numeric: true,
        });
        if start.year != end.year {
            tokens.push(Token {
                text: y4b,
                op: RawOp::Year {
                    end: true,
                    digits: 1,
                },
                numeric: true,
            });
        }
    } else {
        tokens.push(Token {
            text: num_str((start.year as u32) % 100, 2),
            op: RawOp::Year {
                end: false,
                digits: 2,
            },
            numeric: true,
        });
        if start.year != end.year {
            tokens.push(Token {
                text: num_str((end.year as u32) % 100, 2),
                op: RawOp::Year {
                    end: true,
                    digits: 2,
                },
                numeric: true,
            });
        }
    }

    // Month names from the candidate list (if any).
    if let Some((width, standalone)) = month_choice {
        let list = raw_month_list(raw, width, standalone);
        let na = list.get(usize::from(start.month - 1))?.as_str();
        if !na.is_empty() {
            tokens.push(Token {
                text: na.to_owned(),
                op: RawOp::MonthName {
                    end: false,
                    width,
                    standalone,
                },
                numeric: false,
            });
        }
        if arm_index != 0 {
            let nb = list.get(usize::from(end.month - 1))?.as_str();
            if !nb.is_empty() {
                tokens.push(Token {
                    text: nb.to_owned(),
                    op: RawOp::MonthName {
                        end: true,
                        width,
                        standalone,
                    },
                    numeric: false,
                });
            }
        }
    }

    // Numeric months (2-digit and 1-digit).
    for width in [2_u8, 1] {
        tokens.push(Token {
            text: num_str(u32::from(start.month), width),
            op: RawOp::Month {
                end: false,
                digits: width,
            },
            numeric: true,
        });
        if arm_index != 0 {
            tokens.push(Token {
                text: num_str(u32::from(end.month), width),
                op: RawOp::Month {
                    end: true,
                    digits: width,
                },
                numeric: true,
            });
        }
    }

    // Days (always distinct in `samples::RANGES`).
    for (is_end, day) in [(false, start.day), (true, end.day)] {
        for width in [2_u8, 1] {
            tokens.push(Token {
                text: num_str(u32::from(day), width),
                op: RawOp::Day {
                    end: is_end,
                    digits: width,
                },
                numeric: true,
            });
        }
    }

    // Match longest tokens first; on equal length prefer MonthName over numeric
    // tokens so CJK month names (`3月`) win over bare digits.
    tokens.sort_by(|left, right| {
        right
            .text
            .len()
            .cmp(&left.text.len())
            .then_with(|| left.numeric.cmp(&right.numeric))
    });
    Some(tokens)
}

/// Scans `sample` left-to-right into fields and literal slices using digit and
/// trailing alphabetic boundary checks so short month names never match
/// mid-word inside longer month names (e.g. `maalis` inside `maaliskuuta`),
/// while still allowing attached leading prefixes (e.g. Hebrew `במרץ`).
fn tokenize_arm<'a>(sample: &'a str, tokens: &[Token<'a>], zero: char) -> Vec<RawOp<'a>> {
    let mut ops: Vec<RawOp<'a>> = Vec::with_capacity(16);
    let mut pos = 0;
    let mut lit_start = 0;
    while pos < sample.len() {
        let rest = &sample[pos..];
        let prev = sample[..pos].chars().next_back();
        let prev_is_digit = prev.is_some_and(|c| in_digits(c, zero));
        let found = tokens.iter().find(|tok| {
            if !rest.starts_with(&tok.text) {
                return false;
            }
            let next = rest[tok.text.len()..].chars().next();
            if tok.numeric {
                let next_is_digit = next.is_some_and(|c| in_digits(c, zero));
                !prev_is_digit && !next_is_digit
            } else {
                let starts_digit = tok.text.chars().next().is_some_and(|c| in_digits(c, zero));
                let ends_alpha = tok
                    .text
                    .chars()
                    .next_back()
                    .is_some_and(char::is_alphabetic);
                let next_is_alpha = next.is_some_and(char::is_alphabetic);
                !(starts_digit && prev_is_digit || ends_alpha && next_is_alpha)
            }
        });
        if let Some(tok) = found {
            if pos > lit_start {
                ops.push(RawOp::Literal(&sample[lit_start..pos]));
            }
            ops.push(tok.op);
            pos += tok.text.len();
            lit_start = pos;
        } else {
            pos += rest.chars().next().map_or(1, char::len_utf8);
        }
    }
    if lit_start < sample.len() {
        ops.push(RawOp::Literal(&sample[lit_start..]));
    }
    ops
}

/// Verifies structural invariants, worst-case 128-byte output width, and
/// byte-exact round-trip for a recovered arm.
#[allow(clippy::too_many_arguments)]
fn verify_arm(
    skeleton: &str,
    arm_index: usize,
    sample: &str,
    start: Civil,
    end: Civil,
    ops: &[RawOp<'_>],
    raw: &RawFacts,
    widest: &Widest,
    digits: DigitSystem,
) -> Option<()> {
    if ops.len() > RANGE_OPS_MAX {
        return None;
    }
    let has_day_a = ops
        .iter()
        .any(|op| matches!(op, RawOp::Day { end: false, .. }));
    let has_day_b = ops
        .iter()
        .any(|op| matches!(op, RawOp::Day { end: true, .. }));
    if !has_day_a || !has_day_b {
        return None;
    }
    let has_month = |wanted_end: bool| {
        ops.iter().any(|op| {
            matches!(
                op,
                RawOp::Month { end: is_end, .. } | RawOp::MonthName { end: is_end, .. }
                    if *is_end == wanted_end
            )
        })
    };
    let has_year = |wanted_end: bool| {
        ops.iter()
            .any(|op| matches!(op, RawOp::Year { end: is_end, .. } if *is_end == wanted_end))
    };
    if arm_index == 1 && (!has_month(false) || !has_month(true)) {
        return None;
    }
    if arm_index == 2
        && (!has_year(false) || !has_year(true) || !has_month(false) || !has_month(true))
    {
        return None;
    }
    if skeleton != "MMMd" && !has_year(false) && !has_year(true) {
        return None;
    }
    if widest_raw_range(ops, widest) > DATE_TEXT_MAX {
        return None;
    }
    let da = CivilDate::new(start.year, start.month, start.day)?;
    let db = CivilDate::new(end.year, end.month, end.day)?;
    let mut check = DateText::EMPTY;
    if !write_raw_ops(ops, da, db, raw, digits, &mut check) || check.as_str() != sample {
        return None;
    }
    Some(())
}

/// The raw month list matching `(width, standalone)`.
fn raw_month_list(raw: &RawFacts, width: Width, standalone: bool) -> &[String] {
    match month_list(width, standalone) {
        0 => &raw.months,
        1 => &raw.months_short,
        2 => &raw.months_standalone,
        3 => &raw.months_standalone_short,
        _ => &raw.months_standalone_narrow,
    }
}

/// The widest byte length `ops` can write for years `1..=9999`.
fn widest_raw_range(ops: &[RawOp<'_>], widest: &Widest) -> usize {
    let digits = |count: u8, at_least: u8| usize::from(count.max(at_least)) * widest.digit;
    ops.iter()
        .map(|&op| match op {
            RawOp::Literal(s) => s.len(),
            RawOp::MonthName {
                width, standalone, ..
            } => widest.months[month_list(width, standalone)],
            RawOp::Year { digits: 2, .. } => digits(2, 2),
            RawOp::Year { digits: count, .. } => digits(count, 4),
            RawOp::Month { digits: count, .. } | RawOp::Day { digits: count, .. } => {
                digits(count, 2)
            }
        })
        .sum()
}

/// Renders `ops` during derive-time round-trip verification.
fn write_raw_ops(
    ops: &[RawOp<'_>],
    a: CivilDate,
    b: CivilDate,
    raw: &RawFacts,
    digits: DigitSystem,
    out: &mut DateText,
) -> bool {
    for &op in ops {
        let ok = match op {
            RawOp::Literal(s) => out.push(s),
            RawOp::Year {
                end,
                digits: fewest,
            } => {
                let d = if end { b } else { a };
                let (val, width) = if fewest == 2 {
                    (year_of_era(d.year()).0 % 100, 2)
                } else {
                    (year_of_era(d.year()).0, fewest)
                };
                write_digits(val, width, digits, out)
            }
            RawOp::Month {
                end,
                digits: fewest,
            } => {
                let d = if end { b } else { a };
                write_digits(u32::from(d.month()), fewest, digits, out)
            }
            RawOp::MonthName {
                end,
                width,
                standalone,
            } => {
                let d = if end { b } else { a };
                let list = raw_month_list(raw, width, standalone);
                let Some(name) = list.get(usize::from(d.month() - 1)) else {
                    return false;
                };
                out.push(name)
            }
            RawOp::Day {
                end,
                digits: fewest,
            } => {
                let d = if end { b } else { a };
                write_digits(u32::from(d.day()), fewest, digits, out)
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Renders compiled `ops` for `(a, b)` into `out` with zero allocation.
fn write_range_ops(
    ops: &[RangeOp],
    a: CivilDate,
    b: CivilDate,
    loc: &Locale,
    out: &mut DateText,
) -> bool {
    let dates = loc.dates();
    let arena = loc.arena();
    let digits = DigitSystem::from_zero(loc.digits().zero()).unwrap_or(DigitSystem::LATIN);
    for &op in ops {
        let ok = match op {
            RangeOp::Literal(start, len) => {
                let start = usize::from(start);
                out.push(
                    arena
                        .get(start..start + usize::from(len))
                        .unwrap_or_default(),
                )
            }
            RangeOp::Year {
                end,
                digits: fewest,
            } => {
                let d = if end { b } else { a };
                let (val, width) = if fewest == 2 {
                    (year_of_era(d.year()).0 % 100, 2)
                } else {
                    (year_of_era(d.year()).0, fewest)
                };
                write_digits(val, width, digits, out)
            }
            RangeOp::Month {
                end,
                digits: fewest,
            } => {
                let d = if end { b } else { a };
                write_digits(u32::from(d.month()), fewest, digits, out)
            }
            RangeOp::MonthName {
                end,
                width,
                standalone,
            } => {
                let d = if end { b } else { a };
                let month = usize::from(d.month() - 1);
                out.push(loc.text(dates.months[month_list(width, standalone)][month]))
            }
            RangeOp::Day {
                end,
                digits: fewest,
            } => {
                let d = if end { b } else { a };
                write_digits(u32::from(d.day()), fewest, digits, out)
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

/// Copies `ops` without `Op::Year` (and any `Op::Era` dropped alongside it)
/// and its joining literal into `out`, returning the new op count, or `0`
/// when `ops` has no `Op::Year` or no other non-literal field remains.
///
/// - Leading year (`ja_JP` `y年M月d日`, `ko_KR` `y년 MMMM d일`): drops `Year`
///   and the literal immediately after it.
/// - Trailing year (`en_US` `MMMM d, y`, `es_ES` `d 'de' MMMM 'de' y`,
///   `ru_RU` `d MMMM y 'г'.`, `th_TH` `d MMMM G y`): drops the literal
///   immediately before `Year`/`Era`, `Year`/`Era`, and any trailing suffix
///   literal after `Year` when no other field follows.
/// - Middle year (`DateTime`): drops the literal immediately before `Year`
///   and `Year`.
fn without_year(ops: &[Op], out: &mut [Op; OPS_MAX]) -> usize {
    let has_year = ops.iter().any(|op| matches!(op, Op::Year(_)));
    let has_other = ops
        .iter()
        .any(|op| !matches!(op, Op::Year(_) | Op::Era(_) | Op::Literal(..)));
    if !has_year || !has_other {
        return 0;
    }
    let mut len = 0;
    let mut skip_next_lit = false;
    for (i, &op) in ops.iter().enumerate() {
        match op {
            Op::Year(_) | Op::Era(_) => {
                if len > 0 && matches!(out[len - 1], Op::Literal(..)) {
                    len -= 1;
                }
                let has_after = ops[i + 1..]
                    .iter()
                    .any(|o| !matches!(o, Op::Year(_) | Op::Era(_) | Op::Literal(..)));
                if len == 0 || !has_after {
                    skip_next_lit = true;
                }
            }
            Op::Literal(..) => {
                if skip_next_lit {
                    skip_next_lit = false;
                } else if len < OPS_MAX {
                    out[len] = op;
                    len += 1;
                }
            }
            other => {
                skip_next_lit = false;
                if len < OPS_MAX {
                    out[len] = other;
                    len += 1;
                }
            }
        }
    }
    len
}

/// Midnight on `day`.
const fn midnight(day: CivilDate) -> CivilDateTime {
    // 00:00:00.000 is always valid for any `CivilDate`.
    match CivilDateTime::new(day, 0, 0, 0, 0) {
        Some(at) => at,
        None => unreachable!(),
    }
}

/// Formats `{start} – {end}` into `DateText`; `None` if it does not fit.
fn join_texts(start: &DateText, end: &DateText) -> Option<DateText> {
    let mut out = DateText::EMPTY;
    (out.push(start.as_str()) && out.push(FALLBACK_SEP) && out.push(end.as_str())).then_some(out)
}

/// Formats `day` in `form` with its year left off when `form` holds a year
/// alongside other date fields (`DateForm::Medium` uses `DateForm::MonthDay`;
/// other forms strip `Op::Year` and its joining literal). Falls back to the
/// full `date(midnight(day), form, loc)` when the form has no other field or
/// uses ISO 8601.
fn start_without_year(day: CivilDate, form: DateForm, loc: &Locale) -> DateText {
    if form == DateForm::Medium {
        let md = loc.dates().ops(DateForm::MonthDay);
        if !md.is_empty() {
            let mut out = DateText::EMPTY;
            if write(md, loc.arena(), midnight(day), loc, &mut out) {
                return out;
            }
        }
    }
    let ops = loc.dates().ops(form);
    if !ops.is_empty() {
        let mut stripped = [Op::DayPeriod; OPS_MAX];
        let len = without_year(ops, &mut stripped);
        if len > 0 {
            let mut out = DateText::EMPTY;
            if write(&stripped[..len], loc.arena(), midnight(day), loc, &mut out) {
                return out;
            }
        }
    }
    date(midnight(day), form, loc)
}

/// The form a range of days from `a` to `b` is written in for `form`. A
/// range is of days, so the time forms and [`DateForm::DateTime`] write
/// their dates as [`DateForm::Medium`] does (its recovered skeleton too);
/// a weekday form over a week or more writes [`DateForm::Full`]'s dates,
/// which tell apart what its weekdays alone cannot (two Mondays).
fn range_form(a: CivilDate, b: CivilDate, form: DateForm) -> DateForm {
    match form {
        DateForm::Time | DateForm::TimeSeconds | DateForm::DateTime => DateForm::Medium,
        DateForm::WeekdayShort | DateForm::WeekdayLong if (b.days() - a.days()).abs() >= 7 => {
            DateForm::Full
        }
        other => other,
    }
}

/// `{start} – {end}` fallback for two different days, dropping the start year
/// when `elide_start_year` is true; promotes `MonthDay` to `Medium` across
/// years, and writes a range inside the one month or year its form shows
/// once. Chains to `Medium` then ISO 8601 when the text would not fit (so
/// nothing is ever cut) or its two ends would read the same: days a century
/// apart in a form of two-digit years, or an era apart in one with no era.
fn fallback(
    a: CivilDate,
    b: CivilDate,
    form: DateForm,
    elide_start_year: bool,
    loc: &Locale,
) -> DateText {
    let same_year = a.year() == b.year();
    let effective = if !same_year && form == DateForm::MonthDay {
        DateForm::Medium
    } else {
        form
    };
    // Compared as text, not by month and year: where the locale's pattern
    // fell back, these forms write whole dates, and both ends count.
    if same_year && matches!(effective, DateForm::Year | DateForm::YearMonth) {
        let start = date(midnight(a), effective, loc);
        if start.as_str() == date(midnight(b), effective, loc).as_str() {
            return start;
        }
    }
    for form in [effective, DateForm::Medium] {
        let start = if same_year && elide_start_year {
            start_without_year(a, form, loc)
        } else {
            date(midnight(a), form, loc)
        };
        let end = date(midnight(b), form, loc);
        if start.as_str() != end.as_str()
            && let Some(out) = join_texts(&start, &end)
        {
            return out;
        }
    }
    let iso_a = iso_date(a);
    let iso_b = iso_date(b);
    join_texts(&iso_a, &iso_b).unwrap_or(iso_a)
}

/// The date range from `a` to `b` in `form`, as `loc` writes it, with no
/// allocation.
///
/// For [`DateForm::Medium`] (`yMMMd`), [`DateForm::Numeric`] (`yMd`) and
/// [`DateForm::MonthDay`] (`MMMd`), uses the locale's recovered OS interval
/// pattern (same month, same year, or across years) when recovery verified
/// byte for byte; when `a == b`, formats `a` with that skeleton's single-date
/// template so a one-day range matches the surrounding intervals (as [`date`]
/// writes it when the locale has no such template).
///
/// For all other forms, and whenever a skeleton fell back
/// ([`Fallbacks::RANGES`]) or `loc` carries no range samples (such as
/// [`Locale::ascii`]), writes `{start} – {end}` with the year left off the
/// start when both share it (promoting [`DateForm::MonthDay`] to
/// [`DateForm::Medium`] across years so the year is never elided across
/// years). A range inside the one month or year its form shows is written
/// once (`Mar 2026` for [`DateForm::YearMonth`] within March, `2026` for
/// [`DateForm::Year`]), and two days the form would write alike (a century
/// apart, with two-digit years) take [`DateForm::Medium`]'s text, then ISO
/// 8601's.
///
/// A range is of days: [`DateForm::Time`], [`DateForm::TimeSeconds`] and
/// [`DateForm::DateTime`] write the dates as [`DateForm::Medium`] does. A
/// weekday form writes two weekdays within a week (`Mon – Fri`) and
/// [`DateForm::Full`]'s dates over a week or more, which its weekdays alone
/// could not tell apart.
///
/// When `a > b` (reversed dates), preserves caller order via the non-eliding
/// `{date(a)} – {date(b)}` fallback (still promoting [`DateForm::MonthDay`]
/// to [`DateForm::Medium`] across years) rather than silently swapping
/// endpoints.
#[must_use]
pub fn date_range(a: CivilDate, b: CivilDate, form: DateForm, loc: &Locale) -> DateText {
    let dates = loc.dates();
    let ranges = &dates.ranges;
    let form = range_form(a, b, form);

    // Reversed dates: preserve caller order via non-eliding fallback.
    if a > b {
        return fallback(a, b, form, false, loc);
    }

    // Same civil day: single date (using the skeleton's template when recovered).
    if a == b {
        if let Some(slot) = skeleton_slot(form)
            && ranges.has(slot)
        {
            let ops = dates.range_single_ops(slot);
            let mut out = DateText::EMPTY;
            if !ops.is_empty() && write(ops, loc.arena(), midnight(a), loc, &mut out) {
                return out;
            }
        }
        return date(midnight(a), form, loc);
    }

    // Recovered OS interval pattern (`a < b`).
    if let Some(slot) = skeleton_slot(form)
        && ranges.has(slot)
    {
        let arm = if a.year() != b.year() {
            2
        } else {
            usize::from(a.month() != b.month())
        };
        let mut out = DateText::EMPTY;
        if write_range_ops(ranges.arm(slot, arm), a, b, loc, &mut out) {
            return out;
        }
    }

    fallback(a, b, form, true, loc)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(year: i32, month: u8, day: u8) -> CivilDate {
        CivilDate::new(year, month, day).unwrap()
    }

    #[test]
    fn range_op_is_4_bytes() {
        assert_eq!(size_of::<RangeOp>(), 4);
    }

    #[test]
    fn without_year_strips_leading_trailing_middle_and_era() {
        let all = Names {
            months: [true; 5],
            weekdays: [true; 6],
            periods: true,
            eras: [true; 2],
        };
        for (pat, expected_ops) in [
            ("MMMM d, y", 3),            // en_US: MMMM " " d
            ("d 'de' MMMM 'de' y", 3),   // es_ES: d " de " MMMM
            ("d MMMM y\u{202f}'г'.", 3), // ru_RU: d " " MMMM
            ("y年M月d日", 4),            // ja_JP: M "月" d "日"
            ("y년 MMMM d일", 4),         // ko_KR: MMMM " " d "일"
            ("d MMMM G y", 3),           // th_TH: d " " MMMM
            ("y", 0),                    // single field -> not stripped
        ] {
            let mut arena = String::new();
            let mut push = |s: &str| {
                let span = Span::new(arena.len(), s.len());
                arena.push_str(s);
                span
            };
            let (compiled, _) = pattern::compile(pat, all, &mut push).unwrap();
            let mut out = [Op::DayPeriod; OPS_MAX];
            let len = without_year(compiled.ops(), &mut out);
            assert_eq!(len, expected_ops, "{pat:?}");
        }
    }

    #[test]
    fn ascii_range_uses_fallback_and_handles_reversed_and_same_day() {
        let ascii = Locale::ascii();
        let a = day(2026, 3, 2);
        let b = day(2026, 3, 9);
        let c = day(2027, 1, 15);
        assert_eq!(
            date_range(a, a, DateForm::Medium, &ascii).as_str(),
            "2 Mar 2026"
        );
        assert_eq!(
            date_range(a, b, DateForm::Medium, &ascii).as_str(),
            "2 Mar \u{2013} 9 Mar 2026"
        );
        assert_eq!(
            date_range(a, c, DateForm::MonthDay, &ascii).as_str(),
            "2 Mar 2026 \u{2013} 15 Jan 2027"
        );
        // Reversed: preserves caller order, no elision.
        assert_eq!(
            date_range(b, a, DateForm::Medium, &ascii).as_str(),
            "9 Mar 2026 \u{2013} 2 Mar 2026"
        );
        assert_eq!(
            date_range(c, a, DateForm::MonthDay, &ascii).as_str(),
            "15 Jan 2027 \u{2013} 2 Mar 2026"
        );
        // Year form: single year when shared, joined when different.
        assert_eq!(date_range(a, b, DateForm::Year, &ascii).as_str(), "2026");
        assert_eq!(
            date_range(a, c, DateForm::Year, &ascii).as_str(),
            "2026 \u{2013} 2027"
        );
    }
}
