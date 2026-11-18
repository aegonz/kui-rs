//! Text tests that need the rest of kui: the frame metrics collector and
//! text damage. The engine's own tests live beside it in kui-text.

#[cfg(feature = "metrics")]
mod counters {
    use crate::style::TextStyle;
    use crate::text::TextMeasurer;

    #[test]
    fn a_measure_miss_also_counts_into_the_frame_collector() {
        // The frame collector is process-wide and other tests reset it, so a
        // reading proves the bump only when no reset lands between its two
        // reads. A few attempts find such a window; without the bump no
        // attempt can see either count move.
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let bumped = (0..64).any(|attempt| {
            let before = crate::metrics::collect_metrics().text;
            let content = format!("counters: frame collector {attempt}");
            let _ = measurer.measure(&content, &style, None);
            let after = crate::metrics::collect_metrics().text;
            after.shape_invocations > before.shape_invocations
                && after.text_lock_acquisitions > before.text_lock_acquisitions
        });
        assert!(bumped, "a measure miss feeds FrameMetrics::text");
    }
}

/// GPU-17 (`framework-audit-2026-09-22-correctness.md:135`): mixed-direction
/// text with a bidi paragraph separator cosmic-text does not split on.
mod gpu17 {
    use crate::layout::Point;
    use crate::render::TextPrimitive;
    use crate::text::TextMeasurer;

    const HEBREW: &str = "\u{05E9}\u{05DC}\u{05D5}\u{05DD}";
    const ARABIC: &str = "\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}";

    /// The audit's five inputs (the same as kui-text's `gpu17` tests). Each
    /// panicked in `ShapeLine::build`.
    fn inputs() -> [String; 5] {
        [
            format!("a\u{2029}{HEBREW}"),
            format!("{HEBREW}\u{2029}a"),
            format!("x\u{0085}{ARABIC}"),
            format!("\u{001C}{HEBREW}"),
            format!("{HEBREW}\u{2029}123"),
        ]
    }

    #[test]
    fn each_input_has_damage_bounds() {
        let measurer = TextMeasurer::new();
        for input in inputs() {
            let text = TextPrimitive::new(input.as_str(), Point::new(4.0, 4.0));
            let bounds = crate::damage::text_damage_bounds(&text, Some(&measurer));
            assert!(
                bounds.is_some_and(|bounds| bounds.height() > 0.0),
                "{input:?}: {bounds:?}"
            );
        }
    }
}
