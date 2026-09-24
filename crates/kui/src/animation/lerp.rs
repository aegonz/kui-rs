use crate::icon::IconPalette;
use crate::layout::{Point, Rect, Size};
use crate::style::Color;

/// A vector-arithmetic value the animation system can interpolate.
///
/// `AnimatableData` is the SwiftUI-style "intermediate" representation: a
/// type that supports addition, subtraction, scalar multiplication, and a
/// magnitude-squared norm. Animations operate in this space, then convert
/// back to the public type via [`Animatable::from_animatable_data`].
pub trait AnimatableData: Clone + Send + Sync + 'static {
    /// Additive identity (zero vector).
    fn zero() -> Self;

    /// `self + rhs`.
    fn add(self, rhs: Self) -> Self;

    /// `self - rhs`.
    fn sub(self, rhs: Self) -> Self;

    /// `self * scalar`.
    fn scale(self, scalar: f32) -> Self;

    /// Sum of squared components — used to detect convergence.
    fn magnitude_squared(&self) -> f32;
}

impl AnimatableData for () {
    #[inline]
    fn zero() -> Self {}
    #[inline]
    fn add(self, _rhs: Self) -> Self {}
    #[inline]
    fn sub(self, _rhs: Self) -> Self {}
    #[inline]
    fn scale(self, _scalar: f32) -> Self {}
    #[inline]
    fn magnitude_squared(&self) -> f32 {
        0.0
    }
}

impl AnimatableData for f32 {
    #[inline]
    fn zero() -> Self {
        0.0
    }
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self + rhs
    }
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self - rhs
    }
    #[inline]
    fn scale(self, scalar: f32) -> Self {
        self * scalar
    }
    #[inline]
    fn magnitude_squared(&self) -> f32 {
        self * self
    }
}

impl AnimatableData for f64 {
    #[inline]
    fn zero() -> Self {
        0.0
    }
    #[inline]
    fn add(self, rhs: Self) -> Self {
        self + rhs
    }
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        self - rhs
    }
    #[inline]
    fn scale(self, scalar: f32) -> Self {
        self * f64::from(scalar)
    }
    #[inline]
    fn magnitude_squared(&self) -> f32 {
        (self * self) as f32
    }
}

/// SwiftUI-style `AnimatablePair`: combine two animatable types.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AnimatablePair<A, B>(pub A, pub B);

impl<A, B> AnimatableData for AnimatablePair<A, B>
where
    A: AnimatableData,
    B: AnimatableData,
{
    #[inline]
    fn zero() -> Self {
        Self(A::zero(), B::zero())
    }
    #[inline]
    fn add(self, rhs: Self) -> Self {
        Self(self.0.add(rhs.0), self.1.add(rhs.1))
    }
    #[inline]
    fn sub(self, rhs: Self) -> Self {
        Self(self.0.sub(rhs.0), self.1.sub(rhs.1))
    }
    #[inline]
    fn scale(self, scalar: f32) -> Self {
        Self(self.0.scale(scalar), self.1.scale(scalar))
    }
    #[inline]
    fn magnitude_squared(&self) -> f32 {
        self.0.magnitude_squared() + self.1.magnitude_squared()
    }
}

impl<A: AnimatableData, B: AnimatableData> AnimatablePair<A, B> {
    /// First animatable component.
    #[inline]
    pub fn first(&self) -> &A {
        &self.0
    }
    /// Second animatable component.
    #[inline]
    pub fn second(&self) -> &B {
        &self.1
    }
}

/// Tuple `AnimatableData` impls.
macro_rules! impl_animatable_tuple {
    ($($name:ident: $idx:tt),+) => {
        impl<$($name: AnimatableData),+> AnimatableData for ($($name,)+) {
            #[inline]
            fn zero() -> Self {
                ($($name::zero(),)+)
            }
            #[inline]
            fn add(self, rhs: Self) -> Self {
                ($(self.$idx.add(rhs.$idx),)+)
            }
            #[inline]
            fn sub(self, rhs: Self) -> Self {
                ($(self.$idx.sub(rhs.$idx),)+)
            }
            #[inline]
            fn scale(self, scalar: f32) -> Self {
                ($(self.$idx.scale(scalar),)+)
            }
            #[inline]
            fn magnitude_squared(&self) -> f32 {
                0.0 $(+ self.$idx.magnitude_squared())+
            }
        }
    };
}

impl_animatable_tuple!(A: 0, B: 1);
impl_animatable_tuple!(A: 0, B: 1, C: 2);
impl_animatable_tuple!(A: 0, B: 1, C: 2, D: 3);
impl_animatable_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4);
impl_animatable_tuple!(A: 0, B: 1, C: 2, D: 3, E: 4, F: 5);

/// Vec impl: requires equal lengths; pads `zero` if mismatched.
impl<T: AnimatableData> AnimatableData for Vec<T> {
    fn zero() -> Self {
        Vec::new()
    }
    fn add(mut self, rhs: Self) -> Self {
        let n = self.len().max(rhs.len());
        self.resize_with(n, T::zero);
        for (i, value) in rhs.into_iter().enumerate() {
            self[i] = self[i].clone().add(value);
        }
        self
    }
    fn sub(mut self, rhs: Self) -> Self {
        let n = self.len().max(rhs.len());
        self.resize_with(n, T::zero);
        for (i, value) in rhs.into_iter().enumerate() {
            self[i] = self[i].clone().sub(value);
        }
        self
    }
    fn scale(self, scalar: f32) -> Self {
        self.into_iter().map(|value| value.scale(scalar)).collect()
    }
    fn magnitude_squared(&self) -> f32 {
        self.iter().map(AnimatableData::magnitude_squared).sum()
    }
}

/// A type the animation system can interpolate.
///
/// Implement this trait to make a value animatable. The associated
/// [`AnimatableData`] is the type's vector representation; the framework
/// interpolates in that space and converts back via
/// [`from_animatable_data`](Animatable::from_animatable_data).
///
/// SwiftUI parallel: this is the `Animatable` protocol. Most product
/// types decompose via [`AnimatablePair`].
pub trait Animatable: Clone + Send + Sync + 'static {
    /// Vector-arithmetic representation.
    type Data: AnimatableData;

    /// Decompose into vector data.
    fn to_animatable_data(&self) -> Self::Data;

    /// Re-compose from vector data.
    fn from_animatable_data(data: Self::Data) -> Self;

    /// Interpolate from `self` to `target` by `progress` in animatable-data
    /// space. Progress is deliberately not clamped: spring, elastic, back,
    /// and keyframe overshoot must survive until an explicitly bounded sink.
    fn interpolate(&self, target: &Self, progress: f32) -> Self {
        let from = self.to_animatable_data();
        let to = target.to_animatable_data();
        let result = from.clone().add(to.sub(from).scale(progress));
        Self::from_animatable_data(result)
    }
}

// --- Animatable impls for KUI types -----------------------------------------

impl Animatable for f32 {
    type Data = Self;
    #[inline]
    fn to_animatable_data(&self) -> Self::Data {
        *self
    }
    #[inline]
    fn from_animatable_data(data: Self::Data) -> Self {
        data
    }
}

impl Animatable for f64 {
    type Data = Self;
    #[inline]
    fn to_animatable_data(&self) -> Self::Data {
        *self
    }
    #[inline]
    fn from_animatable_data(data: Self::Data) -> Self {
        data
    }
}

impl Animatable for Point {
    type Data = (f32, f32);
    #[inline]
    fn to_animatable_data(&self) -> Self::Data {
        (self.x, self.y)
    }
    #[inline]
    fn from_animatable_data(data: Self::Data) -> Self {
        Self::new(data.0, data.1)
    }
}

impl Animatable for Size {
    type Data = (f32, f32);
    #[inline]
    fn to_animatable_data(&self) -> Self::Data {
        (self.width, self.height)
    }
    #[inline]
    fn from_animatable_data(data: Self::Data) -> Self {
        Self::new(data.0, data.1)
    }
}

impl Animatable for Rect {
    type Data = (f32, f32, f32, f32);
    #[inline]
    fn to_animatable_data(&self) -> Self::Data {
        (
            self.origin.x,
            self.origin.y,
            self.size.width,
            self.size.height,
        )
    }
    #[inline]
    fn from_animatable_data(data: Self::Data) -> Self {
        Self::from_xywh(data.0, data.1, data.2, data.3)
    }
}

impl Animatable for Color {
    type Data = (f32, f32, f32, f32);
    #[inline]
    fn to_animatable_data(&self) -> Self::Data {
        (
            f32::from(self.r) / 255.0,
            f32::from(self.g) / 255.0,
            f32::from(self.b) / 255.0,
            f32::from(self.a) / 255.0,
        )
    }
    #[inline]
    fn from_animatable_data(data: Self::Data) -> Self {
        Self::from_f32(data.0, data.1, data.2, data.3)
    }
}

impl Animatable for IconPalette {
    type Data = (
        (f32, f32, f32, f32),
        (f32, f32, f32, f32),
        (f32, f32, f32, f32),
    );
    #[inline]
    fn to_animatable_data(&self) -> Self::Data {
        (
            self.primary.to_animatable_data(),
            self.secondary.to_animatable_data(),
            self.tertiary.to_animatable_data(),
        )
    }
    #[inline]
    fn from_animatable_data(data: Self::Data) -> Self {
        Self {
            primary: Color::from_animatable_data(data.0),
            secondary: Color::from_animatable_data(data.1),
            tertiary: Color::from_animatable_data(data.2),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpolates_geometry_and_colors() {
        assert_eq!(Animatable::interpolate(&0.0, &10.0, 0.25), 2.5);
        assert_eq!(
            Size::new(10.0, 20.0).interpolate(&Size::new(30.0, 60.0), 0.5),
            Size::new(20.0, 40.0)
        );
        assert_eq!(
            Animatable::interpolate(&Color::BLACK, &Color::WHITE, 0.5),
            Color::rgb(127, 127, 127)
        );
    }

    #[test]
    fn animatable_pair_composes() {
        let from = AnimatablePair(0.0_f32, 0.0_f32);
        let to = AnimatablePair(10.0_f32, 20.0_f32);
        let mid = from.add(to.sub(from).scale(0.5));
        assert_eq!(mid, AnimatablePair(5.0, 10.0));
    }

    #[test]
    fn tuple_animatable_data_works() {
        let from = (0.0_f32, 0.0_f32, 0.0_f32);
        let to = (10.0, 20.0, 30.0);
        let mid = AnimatableData::add(
            from,
            AnimatableData::scale(AnimatableData::sub(to, from), 0.5),
        );
        assert_eq!(mid, (5.0, 10.0, 15.0));
    }

    #[test]
    fn vec_animatable_resizes_and_zero_pads() {
        let from: Vec<f32> = vec![1.0, 2.0];
        let to: Vec<f32> = vec![5.0, 6.0, 7.0];
        let mid = AnimatableData::add(
            from.clone(),
            AnimatableData::scale(AnimatableData::sub(to, from), 0.5),
        );
        assert_eq!(mid, vec![3.0, 4.0, 3.5]);
    }

    #[test]
    fn rect_animates_via_animatable_data() {
        let from = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let to = Rect::from_xywh(20.0, 30.0, 50.0, 60.0);
        assert_eq!(
            from.interpolate(&to, 0.5),
            Rect::from_xywh(10.0, 15.0, 30.0, 35.0)
        );
    }

    #[test]
    fn magnitude_squared_sums_components() {
        let pair = AnimatablePair(3.0_f32, 4.0_f32);
        assert!((pair.magnitude_squared() - 25.0).abs() < 1e-4);
    }

    #[test]
    fn derive_animatable_for_named_struct_round_trips() {
        use kui_macros::Animatable as DeriveAnimatable;

        #[derive(Clone, PartialEq, Debug, DeriveAnimatable)]
        struct Transform {
            translation: Point,
            scale: f32,
            rotation: f32,
        }

        let from = Transform {
            translation: Point::new(0.0, 0.0),
            scale: 1.0,
            rotation: 0.0,
        };
        let to = Transform {
            translation: Point::new(10.0, 20.0),
            scale: 2.0,
            rotation: 1.0,
        };
        let mid = from.interpolate(&to, 0.5);
        assert_eq!(mid.translation, Point::new(5.0, 10.0));
        assert!((mid.scale - 1.5).abs() < 1e-4);
        assert!((mid.rotation - 0.5).abs() < 1e-4);
    }

    #[test]
    fn derive_animatable_for_tuple_struct_round_trips() {
        use kui_macros::Animatable as DeriveAnimatable;

        #[derive(Clone, PartialEq, Debug, DeriveAnimatable)]
        struct Pair(f32, f32);

        let from = Pair(0.0, 0.0);
        let to = Pair(8.0, 16.0);
        let mid = from.interpolate(&to, 0.25);
        assert!((mid.0 - 2.0).abs() < 1e-4);
        assert!((mid.1 - 4.0).abs() < 1e-4);
    }
}
