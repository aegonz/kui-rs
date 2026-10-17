//! RS-05's 32-icon corpus: KUI-owned synthetic symbols (decision D7).
//!
//! client-app's icon set is not copied (KUI-only directive). These are 32
//! distinct 16x16 symbols of one to nine shapes each: regular polygons,
//! stars, rings with dots, and bar groups, in eight sizes of each family.

use std::f32::consts::TAU;
use std::fmt::Write as _;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use kui::SymbolDocument;

/// Icons in the modal.
pub const ICON_COUNT: usize = 32;

fn around(points: usize, radius: impl Fn(usize) -> f32, rotation: f32) -> Vec<(f32, f32)> {
    (0..points)
        .map(|k| {
            let angle = rotation + TAU * k as f32 / points as f32;
            (8.0 + radius(k) * angle.cos(), 8.0 + radius(k) * angle.sin())
        })
        .collect()
}

fn closed_path(points: &[(f32, f32)]) -> String {
    let mut path = String::new();
    for (index, (x, y)) in points.iter().enumerate() {
        let command = if index == 0 { 'M' } else { 'L' };
        let _ = write!(path, "{command}{x:.2} {y:.2} ");
    }
    path.push('Z');
    path
}

/// Icon `index` (0 to 31) as SVG text.
pub fn synthetic_icon_svg(index: usize) -> String {
    let variant = index / 4;
    let body = match index % 4 {
        // Triangle to decagon.
        0 => format!(
            r#"<path d="{}"/>"#,
            closed_path(&around(3 + variant, |_| 7.0, 0.1 * variant as f32))
        ),
        // Four- to eleven-point stars.
        1 => {
            let points = 4 + variant;
            format!(
                r#"<path d="{}"/>"#,
                closed_path(&around(
                    2 * points,
                    |k| if k.is_multiple_of(2) { 7.5 } else { 3.0 },
                    -TAU / 4.0
                ))
            )
        }
        // A ring with one to eight dots.
        2 => {
            let mut body = String::from(
                r#"<path fill-rule="evenodd" d="M8 1a7 7 0 1 0 0 14A7 7 0 0 0 8 1zm0 3a4 4 0 1 1 0 8A4 4 0 0 1 8 4z"/>"#,
            );
            for (x, y) in around(variant + 1, |_| 2.0, 0.0) {
                let _ = write!(body, r#"<circle cx="{x:.2}" cy="{y:.2}" r="0.8"/>"#);
            }
            body
        }
        // Two to nine bars.
        _ => {
            let mut body = String::new();
            for bar in 0..variant + 2 {
                let height = 2.0 + ((bar * 5 + variant * 3) % 12) as f32;
                let x = 1.0 + bar as f32 * 1.6;
                let _ = write!(
                    body,
                    r#"<rect x="{x:.1}" y="{:.1}" width="1.2" height="{height:.1}"/>"#,
                    15.0 - height
                );
            }
            body
        }
    };
    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16">{body}</svg>"#
    )
}

/// The 32 icons, parsed.
pub fn icon_corpus() -> Result<Vec<Arc<SymbolDocument>>> {
    (0..ICON_COUNT)
        .map(|index| {
            SymbolDocument::from_svg(&synthetic_icon_svg(index))
                .map(Arc::new)
                .map_err(|error| anyhow!("synthetic icon {index} does not parse: {error:?}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn the_corpus_has_32_distinct_icons_that_parse() {
        let svgs: HashSet<String> = (0..ICON_COUNT).map(synthetic_icon_svg).collect();
        assert_eq!(svgs.len(), ICON_COUNT, "every icon is distinct");
        assert_eq!(icon_corpus().expect("every icon parses").len(), ICON_COUNT);
    }

    #[test]
    fn every_icon_is_a_16_by_16_symbol() {
        for index in 0..ICON_COUNT {
            let svg = synthetic_icon_svg(index);
            assert!(svg.contains(r#"viewBox="0 0 16 16""#), "{index}: {svg}");
        }
    }
}
