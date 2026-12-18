//! A chart's colours by meaning ([`Role`]), each resolved to a palette
//! slot ([`paint`]), some with an alpha: never a literal, so a scheme or a
//! palette switch re-records no chart record.
//!
//! Until the catalog's colour roles land, each role maps onto a core token
//! ([`token`]): the series ramp walks the accent, warning and chart tokens
//! first, so success and danger come fifth and sixth, and a chart that
//! shows over and under its target in those two ([`series_with`]) skips
//! them in its ramp. A soft colour is its series' slot at an alpha.

use kui_records::Paint;
use kui_widgets::{Look, Token};

/// How many series colours the ramp holds; series `k` takes `k mod 8`.
pub const SERIES: u8 = 8;

/// The alpha a soft colour ([`Role::SeriesSoft`]) draws its series' slot
/// at, out of 255.
pub const SOFT_ALPHA: u8 = 96;

/// The alphas of the sequential and diverging ramps' five steps, out of
/// 255, lightest first.
pub const RAMP_ALPHAS: [u8; 5] = [51, 102, 153, 204, 255];

/// A chart colour by what it shows.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Role {
    /// Series `k`'s line, bar or slice (`k mod 8`).
    Series(u8),
    /// Series `k`'s fill: its colour at [`SOFT_ALPHA`].
    SeriesSoft(u8),
    /// An amount over its target.
    Over,
    /// An amount under its target.
    Under,
    /// The target or budget line.
    Target,
    /// A projection.
    Forecast,
    /// The plot's own background.
    PlotBg,
    /// Step `k` (0 to 4) of the sequential ramp: series 0's colour at
    /// the `k`th of [`RAMP_ALPHAS`].
    Seq(u8),
    /// Step `k` (0 to 4) of the diverging ramp: under at its two strongest
    /// alphas, the axis text at the lightest, over at the two strongest.
    Div(u8),
    /// A gridline.
    Grid,
    /// An axis's labels and the zero line.
    AxisText,
    /// The hover readout's crosshair.
    Crosshair,
}

/// The series ramp's tokens, in order: success and danger fifth and sixth.
const RAMP: [Token; SERIES as usize] = [
    Token::Accent,
    Token::Warning,
    Token::ChartMean,
    Token::AccentLo,
    Token::Success,
    Token::Danger,
    Token::SuccessLo,
    Token::DangerLo,
];

/// The ramp with over and under shown: success and danger left out, the
/// rest in the same order, then the accent's other steps.
const RAMP_OVER_UNDER: [Token; SERIES as usize] = [
    Token::Accent,
    Token::Warning,
    Token::ChartMean,
    Token::AccentLo,
    Token::AccentHi,
    Token::Muted,
    Token::WarningHi,
    Token::WarningLo,
];

/// The core token `role` draws with until the catalog's colour roles land,
/// and the alpha it draws it at.
#[must_use]
pub const fn token(role: Role) -> (Token, u8) {
    match role {
        Role::Series(k) => (RAMP[(k % SERIES) as usize], 255),
        Role::SeriesSoft(k) => (RAMP[(k % SERIES) as usize], SOFT_ALPHA),
        Role::Over => (Token::Danger, 255),
        Role::Under => (Token::Success, 255),
        Role::Target => (Token::Warning, 255),
        Role::Forecast => (Token::Muted, 255),
        Role::PlotBg => (Token::Bg, 255),
        Role::Seq(k) => (RAMP[0], ramp_alpha(k)),
        Role::Div(k) => match k {
            0 => (Token::Success, RAMP_ALPHAS[4]),
            1 => (Token::Success, RAMP_ALPHAS[2]),
            2 => (Token::ChartText, RAMP_ALPHAS[0]),
            3 => (Token::Danger, RAMP_ALPHAS[2]),
            _ => (Token::Danger, RAMP_ALPHAS[4]),
        },
        Role::Grid => (Token::ChartGrid, 255),
        Role::AxisText => (Token::ChartText, 255),
        Role::Crosshair => (Token::ChartMean, 255),
    }
}

/// Ramp step `k`'s alpha, the last step's past it.
const fn ramp_alpha(k: u8) -> u8 {
    let at = if (k as usize) < RAMP_ALPHAS.len() {
        k as usize
    } else {
        RAMP_ALPHAS.len() - 1
    };
    RAMP_ALPHAS[at]
}

/// Series `k`'s colour when the chart shows over and under in their own
/// colours (`over_under`): the ramp without success and danger, so no bar
/// shares a colour with over or under.
#[must_use]
pub const fn series_with(k: u8, over_under: bool) -> (Token, u8) {
    if over_under {
        (RAMP_OVER_UNDER[(k % SERIES) as usize], 255)
    } else {
        token(Role::Series(k))
    }
}

/// Series `k`'s paint in `look`, from the ramp [`series_with`] picks.
#[must_use]
pub const fn series_paint(look: Look, k: u8, over_under: bool) -> Paint {
    let (token, alpha) = series_with(k, over_under);
    with_alpha(look.paint(token), alpha)
}

/// `role`'s paint in `look`: a palette slot, at the role's alpha.
#[must_use]
pub const fn paint(look: Look, role: Role) -> Paint {
    let (token, alpha) = token(role);
    with_alpha(look.paint(token), alpha)
}

/// `paint` with its alpha multiplied by `alpha / 255` (a palette slot's);
/// a literal is kept as it is.
#[must_use]
pub const fn with_alpha(paint: Paint, alpha: u8) -> Paint {
    match paint {
        Paint::Palette { slot, alpha: a } => Paint::Palette {
            slot,
            // Exact for 255 either side; rounded to nearest otherwise.
            alpha: ((a as u32 * alpha as u32 + 127) / 255) as u8,
        },
        Paint::Literal(color) => Paint::Literal(color),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn success_and_danger_come_fifth_and_sixth() {
        let ramp: [Token; 8] = core::array::from_fn(|k| token(Role::Series(k as u8)).0);
        assert_eq!(ramp[4], Token::Success);
        assert_eq!(ramp[5], Token::Danger);
        assert_eq!(token(Role::Series(9)), token(Role::Series(1)), "k mod 8");
        // With over and under shown, the ramp has neither.
        for k in 0..SERIES {
            let (t, _) = series_with(k, true);
            assert!(!matches!(t, Token::Success | Token::Danger), "{k}: {t:?}");
            assert_eq!(series_with(k, false), token(Role::Series(k)));
        }
    }

    #[test]
    fn soft_colours_and_ramps_are_slots_at_an_alpha() {
        assert_eq!(token(Role::SeriesSoft(2)), (Token::ChartMean, SOFT_ALPHA));
        assert_eq!(token(Role::Seq(0)).1, 51);
        assert_eq!(token(Role::Seq(9)).1, 255);
        assert_eq!(token(Role::Div(2)).0, Token::ChartText);
        let slot = Paint::Palette {
            slot: 7,
            alpha: 255,
        };
        assert_eq!(with_alpha(slot, 96), Paint::Palette { slot: 7, alpha: 96 });
        assert_eq!(with_alpha(slot, 255), slot);
        assert_eq!(
            with_alpha(
                Paint::Palette {
                    slot: 7,
                    alpha: 128
                },
                128
            ),
            Paint::Palette { slot: 7, alpha: 64 }
        );
    }
}
