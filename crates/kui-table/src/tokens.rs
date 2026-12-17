//! One role-to-token mapping function for every row, head, tint, alert, and
//! cell-ink token read by `kui-table`.
//!
//! Keeping every colour-role mapping here lets a future token rename (T1) edit
//! one file without touching table geometry or slot painting.

use kui_widgets::Token;

/// Semantic colour roles drawn directly as flat token reads by `kui-table`.
///
/// Named strictly by UI role (never domain terms):
/// - [`Role::Tint`] maps to `Token::RowTint` today;
/// - [`Role::Alert`] maps to translucent `Token::WarningSoft` today so a slot's
///   alert fill tints table-owned hover/selection recipes beneath it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    /// Even-index row flat fill.
    RowBase,
    /// Odd-index alternating row flat fill.
    RowAlt,
    /// A multi-select table's selected row's flat fill (under the cursor
    /// row's recipe on the cursor's).
    RowSelected,
    /// Band tint flat fill (used by ladder tinting).
    #[allow(
        dead_code,
        reason = "mapped here for single-file token ownership (MT-17)"
    )]
    Tint,
    /// Sticky header flat background fill.
    HeadBg,
    /// Sticky header column title ink.
    HeadInk,
    /// The pinned totals row's flat background fill.
    TotalsBg,
    /// The pinned totals row's label ink.
    TotalsLabel,
    /// Opt-in translucent row alert fill.
    Alert,
    /// Row figure/word ink under [`crate::Level::Muted`].
    MutedInk,
    /// Row figure/word/dash ink under [`crate::Level::Stale`],
    /// [`crate::Level::Blank`], and [`crate::Cell::Dash`].
    StaleInk,
    /// Overflow mark (`####`) ink for figures wider than their column track.
    OverflowInk,
}

/// Resolve a table [`Role`] to its theme [`Token`].
#[inline]
#[must_use]
pub(crate) const fn role_token(role: Role) -> Token {
    match role {
        Role::RowBase => Token::RowBg,
        Role::RowAlt => Token::RowAlt,
        Role::RowSelected => Token::AccentSoft,
        Role::Tint => Token::RowTint,
        Role::HeadBg => Token::StickyBg,
        Role::HeadInk => Token::Muted,
        Role::TotalsBg => Token::StickyBg,
        Role::TotalsLabel => Token::Muted,
        Role::Alert => Token::WarningSoft,
        Role::MutedInk => Token::Muted,
        Role::StaleInk => Token::MutedDim,
        Role::OverflowInk => Token::Warning,
    }
}
