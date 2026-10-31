//! Render-primitive snapshots.
//!
//! [`PrimitiveSnapshot`] captures the `Vec<Primitive>` produced by a frame so
//! tests can assert on what kui *would* have drawn — without going through
//! the GPU. This is the fast, default path. For real pixel diffs, see the
//! `pixels` feature.
//!
//! The snapshot exposes both the raw top-level primitive list (via
//! [`PrimitiveSnapshot::raw`]) and *flattened* accessors that recurse into
//! [`Primitive::Group`] entries. Most assertions want the flat view because
//! views compose through groups (`Button` wraps its label in a clipped
//! group, `.overlay(...)` wraps both subtrees, etc.) and tests don't want
//! to walk the structure manually.
//!
//! The two layers serve different use cases:
//!
//! - **Raw** — for structural assertions ("the root produced exactly one
//!   group with a clip and two children").
//! - **Flat** — for content assertions ("a text primitive with content
//!   `Submit` exists *somewhere*"). Defaults for the named matchers.

use kui::layout::Rect;
use kui::render::{
    BackdropBlurPrimitive, CirclePrimitive, GroupPrimitive, ImagePrimitive, LinePrimitive,
    PathPrimitive, Primitive, RectPrimitive, ShadowPrimitive, StaticGraphicPrimitive,
    TextPrimitive,
};
use kui::style::Color;

/// Snapshot of the primitive list produced by a single frame.
///
/// Returned by [`Harness::snapshot`](crate::Harness::snapshot). Owns the
/// captured primitives so tests can hold it across further `pump` cycles
/// to compare against a later frame.
#[derive(Debug, Clone, Default)]
pub struct PrimitiveSnapshot {
    primitives: Vec<Primitive>,
}

impl PrimitiveSnapshot {
    /// Build a snapshot from the renderer's primitive list. Used by
    /// [`Harness::snapshot`](crate::Harness::snapshot); tests rarely need
    /// to call this directly.
    #[must_use]
    pub fn new(primitives: Vec<Primitive>) -> Self {
        Self { primitives }
    }

    /// Top-level primitive list as produced by the renderer, unmodified.
    /// Groups are *not* flattened — use this for structural assertions.
    #[must_use]
    pub fn raw(&self) -> &[Primitive] {
        &self.primitives
    }

    /// Total number of top-level primitives. Groups count as one.
    #[must_use]
    pub fn count(&self) -> usize {
        self.primitives.len()
    }

    /// Walk every primitive in the tree (top-level + every nested
    /// [`Primitive::Group`] member) in render order.
    pub fn walk<'a, F: FnMut(&'a Primitive)>(&'a self, mut visit: F) {
        fn walk_inner<'a, F: FnMut(&'a Primitive)>(p: &'a Primitive, visit: &mut F) {
            visit(p);
            if let Primitive::Group(g) = p {
                for child in &g.primitives {
                    walk_inner(child, visit);
                }
            }
        }
        for p in &self.primitives {
            walk_inner(p, &mut visit);
        }
    }

    /// All text strings that appear anywhere in the snapshot, in render
    /// order. Empty strings are included — `Button` emits a label even
    /// for empty text — so a missing-text assertion is "not present"
    /// rather than "empty string present".
    #[must_use]
    pub fn texts(&self) -> Vec<&str> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Text(t) = p {
                out.push(&t.content[..]);
            }
        });
        out
    }

    /// All text primitives anywhere in the snapshot.
    #[must_use]
    pub fn text_primitives(&self) -> Vec<&TextPrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Text(t) = p {
                out.push(t);
            }
        });
        out
    }

    /// All rectangle primitives anywhere in the snapshot.
    #[must_use]
    pub fn rects(&self) -> Vec<&RectPrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Rect(r) = p {
                out.push(r);
            }
        });
        out
    }

    /// All circle/ellipse primitives anywhere in the snapshot.
    #[must_use]
    pub fn circles(&self) -> Vec<&CirclePrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Circle(c) = p {
                out.push(c);
            }
        });
        out
    }

    /// All line primitives anywhere in the snapshot.
    #[must_use]
    pub fn lines(&self) -> Vec<&LinePrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Line(l) = p {
                out.push(l);
            }
        });
        out
    }

    /// All path primitives anywhere in the snapshot.
    #[must_use]
    pub fn paths(&self) -> Vec<&PathPrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Path(p_) = p {
                out.push(p_);
            }
        });
        out
    }

    /// All shadow primitives anywhere in the snapshot.
    #[must_use]
    pub fn shadows(&self) -> Vec<&ShadowPrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Shadow(s) = p {
                out.push(s);
            }
        });
        out
    }

    /// All image primitives anywhere in the snapshot.
    #[must_use]
    pub fn images(&self) -> Vec<&ImagePrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Image(i) = p {
                out.push(i);
            }
        });
        out
    }

    /// All static-graphic primitives anywhere in the snapshot.
    #[must_use]
    pub fn static_graphics(&self) -> Vec<&StaticGraphicPrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::StaticGraphic(g) = p {
                out.push(g);
            }
        });
        out
    }

    /// All backdrop-blur primitives anywhere in the snapshot.
    #[must_use]
    pub fn backdrop_blurs(&self) -> Vec<&BackdropBlurPrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::BackdropBlur(b) = p {
                out.push(b);
            }
        });
        out
    }

    /// All groups anywhere in the snapshot — nested groups appear after
    /// their parent in render order.
    #[must_use]
    pub fn groups(&self) -> Vec<&GroupPrimitive> {
        let mut out = Vec::new();
        self.walk(|p| {
            if let Primitive::Group(g) = p {
                out.push(g);
            }
        });
        out
    }

    /// First text primitive whose content exactly equals `s`, if any.
    #[must_use]
    pub fn find_text(&self, s: &str) -> Option<&TextPrimitive> {
        self.text_primitives()
            .into_iter()
            .find(|t| &t.content[..] == s)
    }

    /// First text primitive whose content contains `s` as a substring.
    #[must_use]
    pub fn find_text_containing(&self, s: &str) -> Option<&TextPrimitive> {
        self.text_primitives()
            .into_iter()
            .find(|t| t.content.contains(s))
    }

    /// True if any text primitive's content exactly equals `s`.
    #[must_use]
    pub fn contains_text(&self, s: &str) -> bool {
        self.find_text(s).is_some()
    }

    /// True if any text primitive's content contains `s` as a substring.
    #[must_use]
    pub fn contains_text_substring(&self, s: &str) -> bool {
        self.find_text_containing(s).is_some()
    }

    /// True if any rect primitive's solid fill color equals `c`.
    ///
    /// Gradient fills are not considered; for those, walk
    /// [`Self::rects`] manually.
    #[must_use]
    pub fn contains_fill_color(&self, c: Color) -> bool {
        self.rects()
            .iter()
            .any(|r| r.fill.as_ref().and_then(|p| p.as_solid()) == Some(c))
    }

    /// Combined bounding rectangle of every primitive in the snapshot
    /// (recursive). `None` when the snapshot is empty or contains only
    /// primitives that cannot self-report bounds (currently only plain
    /// unmeasured text).
    #[must_use]
    pub fn combined_bounds(&self) -> Option<Rect> {
        let mut combined: Option<Rect> = None;
        for p in &self.primitives {
            if let Some(b) = p.bounds() {
                combined = Some(match combined {
                    Some(c) => c.union(&b),
                    None => b,
                });
            }
        }
        combined
    }

    /// Assert that a text primitive with content `s` exists.
    ///
    /// # Panics
    ///
    /// Panics with a diagnostic listing every text in the snapshot when
    /// no match is found.
    pub fn assert_contains_text(&self, s: &str) {
        assert!(
            self.contains_text(s),
            "kui-test: expected snapshot to contain text {s:?}; saw {:?}",
            self.texts(),
        );
    }

    /// Assert that some text primitive's content contains `s` as a
    /// substring.
    ///
    /// # Panics
    ///
    /// Panics when no text contains the substring.
    pub fn assert_contains_text_substring(&self, s: &str) {
        assert!(
            self.contains_text_substring(s),
            "kui-test: expected snapshot to contain text containing {s:?}; saw {:?}",
            self.texts(),
        );
    }

    /// Assert that no text primitive's content equals `s`.
    ///
    /// # Panics
    ///
    /// Panics when a match is found.
    pub fn assert_not_contains_text(&self, s: &str) {
        assert!(
            !self.contains_text(s),
            "kui-test: expected snapshot NOT to contain text {s:?}; full text list: {:?}",
            self.texts(),
        );
    }

    /// Assert that some rect has solid fill color `c`.
    ///
    /// # Panics
    ///
    /// Panics with the colors that *were* present.
    pub fn assert_fill_color_present(&self, c: Color) {
        if self.contains_fill_color(c) {
            return;
        }
        let actual: Vec<_> = self
            .rects()
            .iter()
            .filter_map(|r| r.fill.as_ref().and_then(|p| p.as_solid()))
            .collect();
        panic!(
            "kui-test: expected snapshot to contain a rect with solid fill {c:?}; \
             solid fills present: {actual:?}",
        );
    }

    /// Assert that the *top-level* primitive list has exactly `n`
    /// entries. Use [`Self::count`] / [`Self::raw`] for non-asserting
    /// inspection.
    ///
    /// # Panics
    ///
    /// Panics when the count differs.
    pub fn assert_primitive_count(&self, n: usize) {
        assert_eq!(
            self.count(),
            n,
            "kui-test: expected exactly {n} top-level primitives, got {}",
            self.count(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui::layout::Point;
    use kui::render::Primitive;
    use kui::style::Paint;

    fn rect(x: f32, y: f32, w: f32, h: f32, color: Color) -> Primitive {
        Primitive::filled_rect(Rect::from_xywh(x, y, w, h), Paint::Solid(color))
    }

    fn text(content: &str, x: f32, y: f32) -> Primitive {
        Primitive::Text(TextPrimitive::new(content, Point::new(x, y)))
    }

    #[test]
    fn flattens_groups_for_content_accessors() {
        let snap = PrimitiveSnapshot::new(vec![
            rect(0.0, 0.0, 10.0, 10.0, Color::RED),
            Primitive::group(vec![
                text("inner", 5.0, 5.0),
                Primitive::group(vec![text("deeper", 6.0, 6.0)]),
            ]),
        ]);
        assert_eq!(snap.count(), 2);
        assert_eq!(snap.texts(), vec!["inner", "deeper"]);
        assert_eq!(snap.rects().len(), 1);
        assert_eq!(snap.groups().len(), 2);
    }

    #[test]
    fn find_text_matches_exact_then_substring() {
        let snap = PrimitiveSnapshot::new(vec![text("Submit order", 0.0, 0.0)]);
        assert!(snap.find_text("Submit order").is_some());
        assert!(snap.find_text("Submit").is_none());
        assert!(snap.find_text_containing("Submit").is_some());
    }

    #[test]
    fn contains_fill_color_finds_solid_fills() {
        let snap = PrimitiveSnapshot::new(vec![
            rect(0.0, 0.0, 1.0, 1.0, Color::RED),
            rect(1.0, 1.0, 1.0, 1.0, Color::BLUE),
        ]);
        assert!(snap.contains_fill_color(Color::RED));
        assert!(snap.contains_fill_color(Color::BLUE));
        assert!(!snap.contains_fill_color(Color::GREEN));
    }

    #[test]
    fn combined_bounds_unions_rect_bounds() {
        let snap = PrimitiveSnapshot::new(vec![
            rect(0.0, 0.0, 10.0, 10.0, Color::RED),
            rect(20.0, 20.0, 5.0, 5.0, Color::BLUE),
        ]);
        let bounds = snap.combined_bounds().expect("rects have bounds");
        assert!((bounds.origin.x - 0.0).abs() < f32::EPSILON);
        assert!((bounds.origin.y - 0.0).abs() < f32::EPSILON);
        assert!((bounds.size.width - 25.0).abs() < f32::EPSILON);
        assert!((bounds.size.height - 25.0).abs() < f32::EPSILON);
    }

    #[test]
    fn combined_bounds_returns_none_for_empty_snapshot() {
        let snap = PrimitiveSnapshot::default();
        assert!(snap.combined_bounds().is_none());
    }

    #[test]
    fn assert_contains_text_succeeds_when_present() {
        let snap = PrimitiveSnapshot::new(vec![text("ok", 0.0, 0.0)]);
        snap.assert_contains_text("ok");
    }

    #[test]
    #[should_panic(expected = "expected snapshot to contain text")]
    fn assert_contains_text_panics_when_missing() {
        let snap = PrimitiveSnapshot::default();
        snap.assert_contains_text("ghost");
    }

    #[test]
    #[should_panic(expected = "expected snapshot NOT to contain text")]
    fn assert_not_contains_text_panics_when_present() {
        let snap = PrimitiveSnapshot::new(vec![text("present", 0.0, 0.0)]);
        snap.assert_not_contains_text("present");
    }

    #[test]
    #[should_panic(expected = "solid fill")]
    fn assert_fill_color_panics_when_missing() {
        let snap = PrimitiveSnapshot::new(vec![rect(0.0, 0.0, 1.0, 1.0, Color::RED)]);
        snap.assert_fill_color_present(Color::BLUE);
    }

    #[test]
    fn assert_primitive_count_matches_top_level_only() {
        let snap = PrimitiveSnapshot::new(vec![Primitive::group(vec![
            text("a", 0.0, 0.0),
            text("b", 0.0, 0.0),
            text("c", 0.0, 0.0),
        ])]);
        snap.assert_primitive_count(1);
        assert_eq!(snap.texts().len(), 3);
    }

    #[test]
    fn contains_text_substring_walks_nested_groups() {
        let snap =
            PrimitiveSnapshot::new(vec![Primitive::group(vec![Primitive::group(vec![text(
                "the result is 42",
                0.0,
                0.0,
            )])])]);
        assert!(snap.contains_text_substring("42"));
        assert!(!snap.contains_text_substring("nope"));
    }
}
