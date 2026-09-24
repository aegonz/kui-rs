use super::*;

mod point_tests {
    use super::*;

    #[test]
    fn test_point_creation() {
        let p = Point::new(10.0, 20.0);
        assert_eq!(p.x, 10.0);
        assert_eq!(p.y, 20.0);
    }

    #[test]
    fn test_point_zero() {
        assert_eq!(Point::ZERO, Point::new(0.0, 0.0));
    }

    #[test]
    fn test_point_from_tuple() {
        let p = Point::from((5.0, 15.0));
        assert_eq!(p, Point::new(5.0, 15.0));
    }

    #[test]
    fn test_point_to_tuple() {
        let p = Point::new(5.0, 15.0);
        assert_eq!(p.to_tuple(), (5.0, 15.0));
    }

    #[test]
    fn test_point_distance() {
        let p1 = Point::new(0.0, 0.0);
        let p2 = Point::new(3.0, 4.0);
        assert_eq!(p1.distance(p2), 5.0);
    }

    #[test]
    fn test_point_lerp() {
        let p1 = Point::new(0.0, 0.0);
        let p2 = Point::new(10.0, 20.0);
        let mid = p1.lerp(p2, 0.5);
        assert_eq!(mid, Point::new(5.0, 10.0));
    }

    #[test]
    fn test_point_offset() {
        let p = Point::new(10.0, 20.0);
        assert_eq!(p.offset(5.0, -5.0), Point::new(15.0, 15.0));
    }

    #[test]
    fn test_point_add() {
        let p1 = Point::new(10.0, 20.0);
        let p2 = Point::new(5.0, 10.0);
        assert_eq!(p1 + p2, Point::new(15.0, 30.0));
    }

    #[test]
    fn test_point_sub() {
        let p1 = Point::new(10.0, 20.0);
        let p2 = Point::new(5.0, 10.0);
        assert_eq!(p1 - p2, Point::new(5.0, 10.0));
    }
}

mod size_tests {
    use super::*;

    #[test]
    fn test_size_creation() {
        let s = Size::new(100.0, 200.0);
        assert_eq!(s.width, 100.0);
        assert_eq!(s.height, 200.0);
    }

    #[test]
    fn test_size_square() {
        let s = Size::square(50.0);
        assert_eq!(s.width, 50.0);
        assert_eq!(s.height, 50.0);
    }

    #[test]
    fn test_size_zero() {
        assert!(Size::ZERO.is_zero());
    }

    #[test]
    fn test_size_is_finite() {
        assert!(Size::new(100.0, 200.0).is_finite());
        assert!(!Size::INFINITY.is_finite());
    }

    #[test]
    fn test_size_area() {
        let s = Size::new(10.0, 20.0);
        assert_eq!(s.area(), 200.0);
    }

    #[test]
    fn test_size_min_max() {
        let s1 = Size::new(10.0, 30.0);
        let s2 = Size::new(20.0, 20.0);
        assert_eq!(s1.min(s2), Size::new(10.0, 20.0));
        assert_eq!(s1.max(s2), Size::new(20.0, 30.0));
    }

    #[test]
    fn test_size_clamp() {
        let s = Size::new(50.0, 150.0);
        let min = Size::new(20.0, 20.0);
        let max = Size::new(100.0, 100.0);
        assert_eq!(s.clamp(min, max), Size::new(50.0, 100.0));
    }

    #[test]
    fn test_size_expand_shrink() {
        let s = Size::new(100.0, 100.0);
        let insets = EdgeInsets::all(10.0);
        assert_eq!(s.expand(insets), Size::new(120.0, 120.0));
        assert_eq!(s.shrink(insets), Size::new(80.0, 80.0));
    }
}

mod rect_tests {
    use super::*;

    #[test]
    fn test_rect_creation() {
        let r = Rect::from_xywh(10.0, 20.0, 100.0, 50.0);
        assert_eq!(r.left(), 10.0);
        assert_eq!(r.top(), 20.0);
        assert_eq!(r.right(), 110.0);
        assert_eq!(r.bottom(), 70.0);
        assert_eq!(r.width(), 100.0);
        assert_eq!(r.height(), 50.0);
    }

    #[test]
    fn test_rect_from_points() {
        let r = Rect::from_points(Point::new(100.0, 100.0), Point::new(0.0, 0.0));
        assert_eq!(r.left(), 0.0);
        assert_eq!(r.top(), 0.0);
        assert_eq!(r.right(), 100.0);
        assert_eq!(r.bottom(), 100.0);
    }

    #[test]
    fn test_rect_from_center() {
        let r = Rect::from_center(Point::new(50.0, 50.0), Size::new(40.0, 20.0));
        assert_eq!(r.left(), 30.0);
        assert_eq!(r.top(), 40.0);
        assert_eq!(r.right(), 70.0);
        assert_eq!(r.bottom(), 60.0);
    }

    #[test]
    fn test_rect_corners() {
        let r = Rect::from_xywh(10.0, 20.0, 100.0, 50.0);
        assert_eq!(r.top_left(), Point::new(10.0, 20.0));
        assert_eq!(r.top_right(), Point::new(110.0, 20.0));
        assert_eq!(r.bottom_left(), Point::new(10.0, 70.0));
        assert_eq!(r.bottom_right(), Point::new(110.0, 70.0));
    }

    #[test]
    fn test_rect_center() {
        let r = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        assert_eq!(r.center(), Point::new(50.0, 25.0));
    }

    #[test]
    fn test_rect_contains_point() {
        let r = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        assert!(r.contains(Point::new(50.0, 50.0)));
        assert!(r.contains(Point::new(0.0, 0.0)));
        assert!(r.contains(Point::new(100.0, 100.0)));
        assert!(!r.contains(Point::new(-1.0, 50.0)));
        assert!(!r.contains(Point::new(101.0, 50.0)));
    }

    #[test]
    fn test_rect_contains_rect() {
        let outer = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let inner = Rect::from_xywh(10.0, 10.0, 50.0, 50.0);
        let overlapping = Rect::from_xywh(50.0, 50.0, 100.0, 100.0);

        assert!(outer.contains_rect(&inner));
        assert!(!outer.contains_rect(&overlapping));
    }

    #[test]
    fn test_rect_intersects() {
        let r1 = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let r2 = Rect::from_xywh(50.0, 50.0, 100.0, 100.0);
        let r3 = Rect::from_xywh(200.0, 200.0, 50.0, 50.0);

        assert!(r1.intersects(&r2));
        assert!(!r1.intersects(&r3));
    }

    /// Audit J13: `Rect::INFINITE` is documented as "covers all space,
    /// never culls" — its edge math must agree. The old
    /// (-inf origin, inf size) representation made `right()` =
    /// -inf + inf = NaN, so `intersects()` was ALWAYS false and
    /// `contains_rect()` never contained anything: the documented
    /// semantics inverted exactly where they matter (culling).
    #[test]
    fn infinite_rect_intersects_and_contains_everything() {
        let samples = [
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Rect::from_xywh(-5000.0, -5000.0, 1.0, 1.0),
            Rect::from_xywh(1.0e9, 1.0e9, 100.0, 100.0),
            Rect::ZERO,
        ];
        for rect in samples {
            assert!(
                Rect::INFINITE.intersects(&rect),
                "INFINITE must intersect {rect:?}"
            );
            assert!(
                rect.intersects(&Rect::INFINITE),
                "{rect:?} must intersect INFINITE"
            );
            assert!(
                Rect::INFINITE.contains_rect(&rect),
                "INFINITE must contain {rect:?}"
            );
        }
        assert!(Rect::INFINITE.contains(Point::new(0.0, 0.0)));
        assert!(Rect::INFINITE.contains(Point::new(-1.0e9, 1.0e9)));
        // Edge math is finite — no NaN poisoning downstream arithmetic.
        assert!(Rect::INFINITE.right().is_finite());
        assert!(Rect::INFINITE.bottom().is_finite());
    }

    #[test]
    fn test_rect_intersection() {
        let r1 = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let r2 = Rect::from_xywh(50.0, 50.0, 100.0, 100.0);

        let intersection = r1.intersection(&r2).unwrap();
        assert_eq!(intersection, Rect::from_xywh(50.0, 50.0, 50.0, 50.0));
    }

    #[test]
    fn test_rect_union() {
        let r1 = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);
        let r2 = Rect::from_xywh(50.0, 50.0, 50.0, 50.0);

        let union = r1.union(&r2);
        assert_eq!(union, Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
    }

    #[test]
    fn test_rect_inset_outset() {
        let r = Rect::from_xywh(10.0, 10.0, 100.0, 100.0);
        let insets = EdgeInsets::all(5.0);

        let inset = r.inset(insets);
        assert_eq!(inset, Rect::from_xywh(15.0, 15.0, 90.0, 90.0));

        let outset = r.outset(insets);
        assert_eq!(outset, Rect::from_xywh(5.0, 5.0, 110.0, 110.0));
    }

    #[test]
    fn test_rect_point_at() {
        let r = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

        assert_eq!(r.point_at(Align2::LEFT_TOP), Point::new(0.0, 0.0));
        assert_eq!(r.point_at(Align2::CENTER_CENTER), Point::new(50.0, 25.0));
        assert_eq!(r.point_at(Align2::RIGHT_BOTTOM), Point::new(100.0, 50.0));
    }

    #[test]
    fn test_rect_align_size() {
        let container = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let size = Size::new(20.0, 20.0);

        let aligned = container.align_size(size, Align2::CENTER_CENTER);
        assert_eq!(aligned, Rect::from_xywh(40.0, 40.0, 20.0, 20.0));

        let top_left = container.align_size(size, Align2::LEFT_TOP);
        assert_eq!(top_left, Rect::from_xywh(0.0, 0.0, 20.0, 20.0));

        let bottom_right = container.align_size(size, Align2::RIGHT_BOTTOM);
        assert_eq!(bottom_right, Rect::from_xywh(80.0, 80.0, 20.0, 20.0));
    }

    #[test]
    fn test_rect_subtract_non_overlapping_returns_self() {
        let r = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let other = Rect::from_xywh(100.0, 100.0, 10.0, 10.0);
        let result = r.subtract(other);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0], r);
    }

    #[test]
    fn test_rect_subtract_exact_equal_returns_empty() {
        let r = Rect::from_xywh(10.0, 10.0, 50.0, 50.0);
        let result = r.subtract(r);
        assert!(
            result.is_empty(),
            "subtracting equal rect should remove everything, got {result:?}"
        );
    }

    #[test]
    fn test_rect_subtract_fully_covered_returns_empty() {
        // `other` strictly contains `self`.
        let r = Rect::from_xywh(20.0, 20.0, 10.0, 10.0);
        let other = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let result = r.subtract(other);
        assert!(
            result.is_empty(),
            "fully covered should be empty, got {result:?}"
        );
    }

    #[test]
    fn test_rect_subtract_partial_overlap_corner_returns_two_strips() {
        // `other` covers the top-left corner of `self`.
        let r = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let other = Rect::from_xywh(-50.0, -50.0, 100.0, 100.0);
        // Intersection: (0,0,50,50). Leaves bottom strip + right strip.
        let result = r.subtract(other);
        assert_eq!(result.len(), 2, "expected 2 strips, got {result:?}");
        // Sum of areas must equal self.area() - intersection.area()
        // = 10000 - 2500 = 7500.
        let total_area: f32 = result.iter().map(|x| x.size.area()).sum();
        assert!(
            (total_area - 7500.0).abs() < 1e-3,
            "uncovered area should be 7500, got {total_area}",
        );
    }

    #[test]
    fn test_rect_subtract_strip_across_middle_returns_two_strips() {
        // `other` cuts a horizontal strip across the middle of `self`.
        let r = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let other = Rect::from_xywh(-50.0, 40.0, 200.0, 20.0);
        // Intersection: (0,40,100,20). Leaves top + bottom strips.
        let result = r.subtract(other);
        assert_eq!(result.len(), 2, "expected 2 strips, got {result:?}");
        let total_area: f32 = result.iter().map(|x| x.size.area()).sum();
        assert!(
            (total_area - 8000.0).abs() < 1e-3,
            "uncovered area should be 8000, got {total_area}",
        );
    }

    #[test]
    fn test_rect_subtract_interior_hole_returns_four_strips() {
        // `other` sits strictly inside `self` — leaves all four strips.
        let r = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let other = Rect::from_xywh(30.0, 30.0, 40.0, 40.0);
        let result = r.subtract(other);
        assert_eq!(result.len(), 4, "expected 4 strips, got {result:?}");
        let total_area: f32 = result.iter().map(|x| x.size.area()).sum();
        assert!(
            (total_area - 8400.0).abs() < 1e-3,
            "uncovered area should be 8400 (10000 - 40*40), got {total_area}",
        );
    }

    #[test]
    fn test_check_local_bounds_valid() {
        let container_size = Size::new(100.0, 100.0);
        let _guard = crate::layout::install_overflow_sink();

        // These should record no overflow events.
        let valid_bounds = [
            Rect::from_xywh(0.0, 0.0, 50.0, 50.0),
            Rect::from_xywh(10.0, 20.0, 50.0, 50.0),
            Rect::from_xywh(80.0, 90.0, 50.0, 50.0),
            Rect::from_xywh(-5.0, -5.0, 50.0, 50.0),
        ];

        for bounds in &valid_bounds {
            bounds.check_local_bounds(container_size, "test");
        }
        let events = crate::layout::drain_layout_overflows();
        assert!(
            events.is_empty(),
            "expected no overflow events for valid local bounds, got: {events:?}",
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    fn test_check_local_bounds_reports_overflow_x() {
        let _guard = crate::layout::install_overflow_sink();
        let container_size = Size::new(100.0, 100.0);
        // 500 >> 100 * 2 → overflow report, not panic.
        let overflow = Rect::from_xywh(500.0, 0.0, 50.0, 50.0);
        overflow.check_local_bounds(container_size, "test");

        let events = crate::layout::drain_layout_overflows();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].container_type, "test");
        assert!((events[0].local_origin.x - 500.0).abs() < 0.01);
    }

    #[test]
    #[cfg(debug_assertions)]
    fn test_check_local_bounds_reports_overflow_y() {
        let _guard = crate::layout::install_overflow_sink();
        let container_size = Size::new(100.0, 100.0);
        let overflow = Rect::from_xywh(0.0, 800.0, 50.0, 50.0);
        overflow.check_local_bounds(container_size, "test");

        let events = crate::layout::drain_layout_overflows();
        assert_eq!(events.len(), 1);
        assert!((events[0].local_origin.y - 800.0).abs() < 0.01);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "not a plausible local coordinate")]
    fn test_check_local_bounds_panics_on_impossible_value() {
        let container_size = Size::new(100.0, 100.0);
        // 1e7 > the ABSOLUTE_PANIC_THRESHOLD (1e6) → genuine bug, panic.
        let impossible = Rect::from_xywh(1.0e7, 0.0, 50.0, 50.0);
        impossible.check_local_bounds(container_size, "test");
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "not a plausible local coordinate")]
    fn test_check_local_bounds_panics_on_nan() {
        let container_size = Size::new(100.0, 100.0);
        let nan = Rect::from_xywh(f32::NAN, 0.0, 50.0, 50.0);
        nan.check_local_bounds(container_size, "test");
    }
}

mod align_tests {
    use super::*;

    #[test]
    fn test_align_to_factor() {
        assert_eq!(Align::Min.to_factor(), 0.0);
        assert_eq!(Align::Center.to_factor(), 0.5);
        assert_eq!(Align::Max.to_factor(), 1.0);
    }

    #[test]
    fn test_align_to_sign() {
        assert_eq!(Align::Min.to_sign(), -1.0);
        assert_eq!(Align::Center.to_sign(), 0.0);
        assert_eq!(Align::Max.to_sign(), 1.0);
    }

    #[test]
    fn test_align_flip() {
        assert_eq!(Align::Min.flip(), Align::Max);
        assert_eq!(Align::Center.flip(), Align::Center);
        assert_eq!(Align::Max.flip(), Align::Min);
    }

    #[test]
    fn test_align_in_range() {
        // Size 20 in range 0..100
        assert_eq!(Align::Min.align_in_range(20.0, 0.0, 100.0), 0.0);
        assert_eq!(Align::Center.align_in_range(20.0, 0.0, 100.0), 40.0);
        assert_eq!(Align::Max.align_in_range(20.0, 0.0, 100.0), 80.0);
    }
}

mod align2_tests {
    use super::*;

    #[test]
    fn test_align2_constants() {
        assert_eq!(Align2::LEFT_TOP, Align2::new(Align::Min, Align::Min));
        assert_eq!(
            Align2::CENTER_CENTER,
            Align2::new(Align::Center, Align::Center)
        );
        assert_eq!(Align2::RIGHT_BOTTOM, Align2::new(Align::Max, Align::Max));
    }

    #[test]
    fn test_align2_flip() {
        assert_eq!(Align2::LEFT_TOP.flip(), Align2::RIGHT_BOTTOM);
        assert_eq!(Align2::CENTER_CENTER.flip(), Align2::CENTER_CENTER);
    }

    #[test]
    fn test_align2_anchor_rect() {
        let pos = Point::new(100.0, 100.0);
        let size = Size::new(40.0, 20.0);

        // LEFT_TOP: rect's top-left at position
        let r1 = Align2::LEFT_TOP.anchor_rect(pos, size);
        assert_eq!(r1.top_left(), pos);

        // CENTER_CENTER: rect's center at position
        let r2 = Align2::CENTER_CENTER.anchor_rect(pos, size);
        assert_eq!(r2.center(), pos);

        // RIGHT_BOTTOM: rect's bottom-right at position
        let r3 = Align2::RIGHT_BOTTOM.anchor_rect(pos, size);
        assert_eq!(r3.bottom_right(), pos);
    }
}

mod edge_insets_tests {
    use super::*;

    #[test]
    fn test_edge_insets_all() {
        let insets = EdgeInsets::all(10.0);
        assert_eq!(insets.top, 10.0);
        assert_eq!(insets.right, 10.0);
        assert_eq!(insets.bottom, 10.0);
        assert_eq!(insets.left, 10.0);
    }

    #[test]
    fn test_edge_insets_symmetric() {
        let insets = EdgeInsets::symmetric(20.0, 10.0);
        assert_eq!(insets.top, 10.0);
        assert_eq!(insets.right, 20.0);
        assert_eq!(insets.bottom, 10.0);
        assert_eq!(insets.left, 20.0);
    }

    #[test]
    fn test_edge_insets_horizontal_vertical() {
        let insets = EdgeInsets::new(10.0, 20.0, 30.0, 40.0);
        assert_eq!(insets.horizontal(), 60.0);
        assert_eq!(insets.vertical(), 40.0);
    }

    #[test]
    fn test_edge_insets_is_zero() {
        assert!(EdgeInsets::ZERO.is_zero());
        assert!(!EdgeInsets::all(1.0).is_zero());
    }
}

mod corner_radii_tests {
    use super::*;

    #[test]
    fn test_corner_radii_all() {
        let radii = CornerRadii::all(8.0);
        assert_eq!(radii.top_left, 8.0);
        assert_eq!(radii.top_right, 8.0);
        assert_eq!(radii.bottom_right, 8.0);
        assert_eq!(radii.bottom_left, 8.0);
    }

    #[test]
    fn test_corner_radii_top() {
        let radii = CornerRadii::top(8.0);
        assert_eq!(radii.top_left, 8.0);
        assert_eq!(radii.top_right, 8.0);
        assert_eq!(radii.bottom_right, 0.0);
        assert_eq!(radii.bottom_left, 0.0);
    }

    #[test]
    fn test_corner_radii_is_uniform() {
        assert!(CornerRadii::all(8.0).is_uniform());
        assert!(!CornerRadii::top(8.0).is_uniform());
    }

    #[test]
    fn test_corner_radii_uniform() {
        assert_eq!(CornerRadii::all(8.0).uniform(), Some(8.0));
        assert_eq!(CornerRadii::top(8.0).uniform(), None);
    }

    #[test]
    fn test_corner_radii_clamp_to_size() {
        let radii = CornerRadii::all(100.0);
        let clamped = radii.clamp_to_size(Size::new(40.0, 60.0));
        // Max radius is min(40/2, 60/2) = 20
        assert_eq!(clamped.top_left, 20.0);
    }

    #[test]
    fn test_corner_radii_from_f32() {
        let radii: CornerRadii = 8.0.into();
        assert_eq!(radii, CornerRadii::all(8.0));
    }
}
