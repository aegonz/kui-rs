//! 2D affine transformations for the rendering system.
//!
//! This module provides [`Transform2D`] for composable 2D transformations
//! including translation, scale, and rotation.

use super::{Point, Rect, Size};

/// 2D affine transformation matrix.
///
/// Stored as a 2x3 matrix in row-major order:
/// ```text
/// | a  b  tx |
/// | c  d  ty |
/// | 0  0  1  |
/// ```
///
/// The matrix is stored as `[a, b, c, d, tx, ty]` for efficiency.
///
/// # Example
///
/// ```
/// use kui::layout::{Transform2D, Point};
///
/// // Create a translation
/// let t = Transform2D::translate(10.0, 20.0);
/// let p = t.transform_point(Point::new(5.0, 5.0));
/// assert_eq!(p, Point::new(15.0, 25.0));
///
/// // Compose transforms
/// let t1 = Transform2D::translate(10.0, 0.0);
/// let t2 = Transform2D::translate(0.0, 20.0);
/// let combined = t1.then(&t2);
/// let p = combined.transform_point(Point::ZERO);
/// assert_eq!(p, Point::new(10.0, 20.0));
/// ```
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform2D {
    /// Matrix elements [a, b, c, d, tx, ty]
    elements: [f32; 6],
}

impl Transform2D {
    /// Identity transform (no-op).
    pub const IDENTITY: Self = Self {
        elements: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };

    /// Create a new transform from matrix elements.
    ///
    /// Elements are in row-major order: `[a, b, c, d, tx, ty]`
    #[inline]
    pub const fn new(a: f32, b: f32, c: f32, d: f32, tx: f32, ty: f32) -> Self {
        Self {
            elements: [a, b, c, d, tx, ty],
        }
    }

    /// Create a translation transform.
    #[inline]
    pub const fn translate(x: f32, y: f32) -> Self {
        Self {
            elements: [1.0, 0.0, 0.0, 1.0, x, y],
        }
    }

    /// Create a uniform scale transform.
    #[inline]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            elements: [sx, 0.0, 0.0, sy, 0.0, 0.0],
        }
    }

    /// Create a uniform scale transform with the same factor for both axes.
    #[inline]
    pub const fn scale_uniform(s: f32) -> Self {
        Self::scale(s, s)
    }

    /// Create a rotation transform (angle in radians, counter-clockwise).
    #[inline]
    pub fn rotate(angle: f32) -> Self {
        let (sin, cos) = angle.sin_cos();
        // Rotation matrix:
        // | cos  -sin |
        // | sin   cos |
        Self {
            elements: [cos, -sin, sin, cos, 0.0, 0.0],
        }
    }

    /// Create a transform from a translation point.
    #[inline]
    pub const fn from_translation(point: Point) -> Self {
        Self::translate(point.x, point.y)
    }

    /// Get the translation component.
    #[inline]
    pub const fn translation(&self) -> Point {
        Point::new(self.elements[4], self.elements[5])
    }

    /// Get the X translation.
    #[inline]
    pub const fn tx(&self) -> f32 {
        self.elements[4]
    }

    /// Get the Y translation.
    #[inline]
    pub const fn ty(&self) -> f32 {
        self.elements[5]
    }

    /// `true` iff this transform is pure translation: the linear part
    /// `[a, b, c, d]` equals the identity `[1, 0, 0, 1]` (within a small
    /// epsilon to absorb float-arithmetic drift in composed transforms).
    /// The translation `(tx, ty)` may be any value.
    ///
    /// Used by the Wave 1 Phase 6 `RepaintBoundary` cache-hit fast path
    /// (`composites/repaint_boundary.rs`) to detect when a replay delta
    /// can be expressed as a `BoundarySlice::replay_delta` annotation
    /// instead of paying `Primitive::transformed()` per cached primitive.
    #[inline]
    pub fn is_translate_only(&self) -> bool {
        const EPS: f32 = 1.0e-5;
        (self.elements[0] - 1.0).abs() < EPS
            && self.elements[1].abs() < EPS
            && self.elements[2].abs() < EPS
            && (self.elements[3] - 1.0).abs() < EPS
    }

    /// Compose two transforms: `self * other`.
    ///
    /// This applies `other` first, then `self`.
    #[inline]
    pub fn then(&self, other: &Self) -> Self {
        let [a1, b1, c1, d1, tx1, ty1] = self.elements;
        let [a2, b2, c2, d2, tx2, ty2] = other.elements;

        Self {
            elements: [
                a1 * a2 + b1 * c2,
                a1 * b2 + b1 * d2,
                c1 * a2 + d1 * c2,
                c1 * b2 + d1 * d2,
                a1 * tx2 + b1 * ty2 + tx1,
                c1 * tx2 + d1 * ty2 + ty1,
            ],
        }
    }

    /// Compose with a translation.
    #[inline]
    pub fn then_translate(&self, x: f32, y: f32) -> Self {
        self.then(&Self::translate(x, y))
    }

    /// Compose with a scale.
    #[inline]
    pub fn then_scale(&self, sx: f32, sy: f32) -> Self {
        self.then(&Self::scale(sx, sy))
    }

    /// Compose with a rotation.
    #[inline]
    pub fn then_rotate(&self, angle: f32) -> Self {
        self.then(&Self::rotate(angle))
    }

    /// Transform a point.
    #[inline]
    pub fn transform_point(&self, point: Point) -> Point {
        let [a, b, c, d, tx, ty] = self.elements;
        Point::new(
            a * point.x + b * point.y + tx,
            c * point.x + d * point.y + ty,
        )
    }

    /// Transform a size (applies scale/rotation, ignores translation).
    #[inline]
    pub fn transform_size(&self, size: Size) -> Size {
        let [a, b, c, d, _, _] = self.elements;
        Size::new(
            (a * size.width + b * size.height).abs(),
            (c * size.width + d * size.height).abs(),
        )
    }

    /// Transform a rectangle.
    ///
    /// For axis-aligned transforms (translation/scale only), this is exact.
    /// For rotation, returns the axis-aligned bounding box of the rotated rectangle.
    pub fn transform_rect(&self, rect: Rect) -> Rect {
        if self.is_translation_only() {
            // Fast path: just translate
            Rect::new(
                Point::new(
                    rect.origin.x + self.elements[4],
                    rect.origin.y + self.elements[5],
                ),
                rect.size,
            )
        } else {
            // General case: transform all corners and compute AABB
            let corners = [
                self.transform_point(rect.origin),
                self.transform_point(Point::new(rect.right(), rect.top())),
                self.transform_point(Point::new(rect.left(), rect.bottom())),
                self.transform_point(Point::new(rect.right(), rect.bottom())),
            ];

            let min_x = corners.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
            let min_y = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
            let max_x = corners
                .iter()
                .map(|p| p.x)
                .fold(f32::NEG_INFINITY, f32::max);
            let max_y = corners
                .iter()
                .map(|p| p.y)
                .fold(f32::NEG_INFINITY, f32::max);

            Rect::from_xywh(min_x, min_y, max_x - min_x, max_y - min_y)
        }
    }

    /// Compute the inverse transform.
    ///
    /// Returns `None` if the matrix is singular (determinant is zero).
    pub fn inverse(&self) -> Option<Self> {
        let [a, b, c, d, tx, ty] = self.elements;
        let det = a * d - b * c;

        if det.abs() < f32::EPSILON {
            return None;
        }

        let inv_det = 1.0 / det;
        Some(Self {
            elements: [
                d * inv_det,
                -b * inv_det,
                -c * inv_det,
                a * inv_det,
                (b * ty - d * tx) * inv_det,
                (c * tx - a * ty) * inv_det,
            ],
        })
    }

    /// Check if this is a pure translation (no rotation or scale).
    #[inline]
    pub fn is_translation_only(&self) -> bool {
        let [a, b, c, d, _, _] = self.elements;
        (a - 1.0).abs() < f32::EPSILON
            && b.abs() < f32::EPSILON
            && c.abs() < f32::EPSILON
            && (d - 1.0).abs() < f32::EPSILON
    }

    /// Check if this is the identity transform.
    #[inline]
    pub fn is_identity(&self) -> bool {
        self.is_translation_only()
            && self.elements[4].abs() < f32::EPSILON
            && self.elements[5].abs() < f32::EPSILON
    }

    /// Get the approximate scale factor (geometric mean of X and Y scale).
    ///
    /// Useful for adjusting stroke widths or determining LOD.
    #[inline]
    pub fn scale_factor(&self) -> f32 {
        let [a, b, c, d, _, _] = self.elements;
        let sx = (a * a + c * c).sqrt();
        let sy = (b * b + d * d).sqrt();
        (sx * sy).sqrt()
    }

    /// Get raw matrix elements for GPU upload.
    #[inline]
    pub const fn as_array(&self) -> [f32; 6] {
        self.elements
    }

    /// Get matrix elements as a 3x2 array for GPU uniform.
    #[inline]
    pub const fn as_mat3x2(&self) -> [[f32; 2]; 3] {
        let [a, b, c, d, tx, ty] = self.elements;
        [[a, c], [b, d], [tx, ty]]
    }
}

impl Default for Transform2D {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl std::ops::Mul for Transform2D {
    type Output = Self;

    fn mul(self, rhs: Self) -> Self {
        self.then(&rhs)
    }
}

impl std::ops::Mul<Point> for Transform2D {
    type Output = Point;

    fn mul(self, point: Point) -> Point {
        self.transform_point(point)
    }
}

impl std::ops::Mul<Rect> for Transform2D {
    type Output = Rect;

    fn mul(self, rect: Rect) -> Rect {
        self.transform_rect(rect)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{FRAC_PI_2, PI};

    const EPSILON: f32 = 0.0001;

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < EPSILON
    }

    fn point_approx_eq(a: Point, b: Point) -> bool {
        approx_eq(a.x, b.x) && approx_eq(a.y, b.y)
    }

    #[test]
    fn test_identity() {
        let t = Transform2D::IDENTITY;
        assert!(t.is_identity());
        assert!(t.is_translation_only());

        let p = Point::new(10.0, 20.0);
        assert_eq!(t.transform_point(p), p);
    }

    #[test]
    fn test_default_is_identity() {
        let t = Transform2D::default();
        assert!(t.is_identity());
    }

    #[test]
    fn test_translate() {
        let t = Transform2D::translate(5.0, 10.0);
        assert!(t.is_translation_only());
        assert!(!t.is_identity());

        let p = Point::new(10.0, 20.0);
        assert_eq!(t.transform_point(p), Point::new(15.0, 30.0));
    }

    #[test]
    fn test_from_translation() {
        let t = Transform2D::from_translation(Point::new(5.0, 10.0));
        let p = Point::new(10.0, 20.0);
        assert_eq!(t.transform_point(p), Point::new(15.0, 30.0));
    }

    #[test]
    fn test_translation_getter() {
        let t = Transform2D::translate(5.0, 10.0);
        assert_eq!(t.translation(), Point::new(5.0, 10.0));
        assert_eq!(t.tx(), 5.0);
        assert_eq!(t.ty(), 10.0);
    }

    #[test]
    fn test_scale() {
        let t = Transform2D::scale(2.0, 3.0);
        assert!(!t.is_translation_only());

        let p = Point::new(10.0, 20.0);
        assert_eq!(t.transform_point(p), Point::new(20.0, 60.0));
    }

    #[test]
    fn test_scale_uniform() {
        let t = Transform2D::scale_uniform(2.0);
        let p = Point::new(10.0, 20.0);
        assert_eq!(t.transform_point(p), Point::new(20.0, 40.0));
    }

    #[test]
    fn test_rotate_90() {
        let t = Transform2D::rotate(FRAC_PI_2);
        let p = Point::new(1.0, 0.0);
        let result = t.transform_point(p);
        assert!(point_approx_eq(result, Point::new(0.0, 1.0)));
    }

    #[test]
    fn test_rotate_180() {
        let t = Transform2D::rotate(PI);
        let p = Point::new(1.0, 0.0);
        let result = t.transform_point(p);
        assert!(point_approx_eq(result, Point::new(-1.0, 0.0)));
    }

    #[test]
    fn test_rotate_negative() {
        let t = Transform2D::rotate(-FRAC_PI_2);
        let p = Point::new(1.0, 0.0);
        let result = t.transform_point(p);
        assert!(point_approx_eq(result, Point::new(0.0, -1.0)));
    }

    #[test]
    fn test_compose_translations() {
        let t1 = Transform2D::translate(5.0, 10.0);
        let t2 = Transform2D::translate(3.0, 7.0);
        let composed = t1.then(&t2);

        let p = Point::new(0.0, 0.0);
        assert_eq!(composed.transform_point(p), Point::new(8.0, 17.0));
    }

    #[test]
    fn test_compose_scale_translate() {
        // Scale first, then translate
        let scale = Transform2D::scale(2.0, 2.0);
        let translate = Transform2D::translate(10.0, 10.0);

        // scale.then(&translate) means: apply translate first, then scale
        // So point (0,0) -> translate -> (10,10) -> scale -> (20,20)
        let t = scale.then(&translate);
        assert_eq!(t.transform_point(Point::ZERO), Point::new(20.0, 20.0));

        // translate.then(&scale) means: apply scale first, then translate
        // So point (5,5) -> scale -> (10,10) -> translate -> (20,20)
        let t2 = translate.then(&scale);
        assert_eq!(
            t2.transform_point(Point::new(5.0, 5.0)),
            Point::new(20.0, 20.0)
        );
    }

    #[test]
    fn test_then_translate() {
        let t = Transform2D::IDENTITY.then_translate(5.0, 10.0);
        assert_eq!(t.transform_point(Point::ZERO), Point::new(5.0, 10.0));
    }

    #[test]
    fn test_then_scale() {
        let t = Transform2D::IDENTITY.then_scale(2.0, 3.0);
        assert_eq!(
            t.transform_point(Point::new(10.0, 10.0)),
            Point::new(20.0, 30.0)
        );
    }

    #[test]
    fn test_then_rotate() {
        let t = Transform2D::IDENTITY.then_rotate(FRAC_PI_2);
        let result = t.transform_point(Point::new(1.0, 0.0));
        assert!(point_approx_eq(result, Point::new(0.0, 1.0)));
    }

    #[test]
    fn test_mul_operator() {
        let t1 = Transform2D::translate(5.0, 10.0);
        let t2 = Transform2D::translate(3.0, 7.0);
        let composed = t1 * t2;

        assert_eq!(composed.transform_point(Point::ZERO), Point::new(8.0, 17.0));
    }

    #[test]
    fn test_mul_point_operator() {
        let t = Transform2D::translate(5.0, 10.0);
        let p = Point::new(10.0, 20.0);
        assert_eq!(t * p, Point::new(15.0, 30.0));
    }

    #[test]
    fn test_inverse_translate() {
        let t = Transform2D::translate(5.0, 10.0);
        let inv = t.inverse().unwrap();

        let p = Point::new(10.0, 20.0);
        let transformed = t.transform_point(p);
        let restored = inv.transform_point(transformed);

        assert!(point_approx_eq(restored, p));
    }

    #[test]
    fn test_inverse_scale() {
        let t = Transform2D::scale(2.0, 4.0);
        let inv = t.inverse().unwrap();

        let p = Point::new(10.0, 20.0);
        let transformed = t.transform_point(p);
        let restored = inv.transform_point(transformed);

        assert!(point_approx_eq(restored, p));
    }

    #[test]
    fn test_inverse_rotate() {
        let t = Transform2D::rotate(0.7);
        let inv = t.inverse().unwrap();

        let p = Point::new(10.0, 20.0);
        let transformed = t.transform_point(p);
        let restored = inv.transform_point(transformed);

        assert!(point_approx_eq(restored, p));
    }

    #[test]
    fn test_inverse_composed() {
        let t = Transform2D::translate(10.0, 20.0)
            .then_scale(2.0, 3.0)
            .then_rotate(0.5);
        let inv = t.inverse().unwrap();

        let p = Point::new(15.0, 25.0);
        let transformed = t.transform_point(p);
        let restored = inv.transform_point(transformed);

        assert!(point_approx_eq(restored, p));
    }

    #[test]
    fn test_inverse_singular() {
        // Zero scale creates a singular matrix
        let t = Transform2D::scale(0.0, 1.0);
        assert!(t.inverse().is_none());
    }

    #[test]
    fn test_transform_rect_translate() {
        let t = Transform2D::translate(10.0, 20.0);
        let rect = Rect::from_xywh(5.0, 5.0, 100.0, 50.0);
        let result = t.transform_rect(rect);

        assert_eq!(result, Rect::from_xywh(15.0, 25.0, 100.0, 50.0));
    }

    #[test]
    fn test_transform_rect_scale() {
        let t = Transform2D::scale(2.0, 2.0);
        let rect = Rect::from_xywh(10.0, 10.0, 50.0, 30.0);
        let result = t.transform_rect(rect);

        assert_eq!(result, Rect::from_xywh(20.0, 20.0, 100.0, 60.0));
    }

    #[test]
    fn test_transform_rect_rotate() {
        // 90 degree rotation
        let t = Transform2D::rotate(FRAC_PI_2);
        let rect = Rect::from_xywh(0.0, 0.0, 10.0, 5.0);
        let result = t.transform_rect(rect);

        // Rotated rectangle's AABB
        assert!(approx_eq(result.width(), 5.0));
        assert!(approx_eq(result.height(), 10.0));
    }

    #[test]
    fn test_mul_rect_operator() {
        let t = Transform2D::translate(10.0, 20.0);
        let rect = Rect::from_xywh(5.0, 5.0, 100.0, 50.0);
        assert_eq!(t * rect, Rect::from_xywh(15.0, 25.0, 100.0, 50.0));
    }

    #[test]
    fn test_transform_size() {
        let t = Transform2D::scale(2.0, 3.0);
        let size = Size::new(10.0, 20.0);
        let result = t.transform_size(size);
        assert_eq!(result, Size::new(20.0, 60.0));
    }

    #[test]
    fn test_scale_factor() {
        let t = Transform2D::scale(2.0, 2.0);
        assert!(approx_eq(t.scale_factor(), 2.0));

        let t2 = Transform2D::scale(2.0, 8.0);
        assert!(approx_eq(t2.scale_factor(), 4.0)); // geometric mean of 2 and 8

        let t3 = Transform2D::IDENTITY;
        assert!(approx_eq(t3.scale_factor(), 1.0));
    }

    #[test]
    fn test_as_array() {
        let t = Transform2D::translate(5.0, 10.0);
        let arr = t.as_array();
        assert_eq!(arr, [1.0, 0.0, 0.0, 1.0, 5.0, 10.0]);
    }

    #[test]
    fn test_as_mat3x2() {
        let t = Transform2D::new(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);
        let mat = t.as_mat3x2();
        assert_eq!(mat, [[1.0, 3.0], [2.0, 4.0], [5.0, 6.0]]);
    }

    #[test]
    fn test_new() {
        let t = Transform2D::new(1.0, 2.0, 3.0, 4.0, 5.0, 6.0);
        let p = Point::new(1.0, 1.0);
        // result = (1*1 + 2*1 + 5, 3*1 + 4*1 + 6) = (8, 13)
        assert_eq!(t.transform_point(p), Point::new(8.0, 13.0));
    }
}
