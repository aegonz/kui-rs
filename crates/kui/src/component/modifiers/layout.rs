//! Layout shaping modifiers: frame, padding, flex, fixed-size, responsive overrides, and alignment guides.
//!
//! Provides [`LayoutModifiers`], one slice of the modifier API. See
//! [`super`] for the full surface; importing [`super::ViewExt`]
//! alone is not enough to call these methods — each sub-trait must
//! be in scope.

use crate::component::layout::{
    AlignmentGuide, AspectRatio, ContentMode, FixedSize, FlexItem, Frame, Hidden, Padding,
    ResponsiveFlexItem, ResponsiveFrame, ResponsiveHidden, ResponsivePadding, SafeAreaEdge,
    SafeAreaInset, ZIndex,
};
use crate::component::traits::View;
use crate::layout::{
    EdgeInsets, Flexibility, GuideValue, HorizontalAlignment, Length, VerticalAlignment,
};
use crate::responsive::{Responsive, ResponsiveFrameSpec};

/// Layout shaping modifiers: frame, padding, flex, fixed-size, responsive overrides, and alignment guides.
///
/// Auto-implemented for every [`View`]. Importing this trait brings the
/// methods below into scope; importing only [`super::ViewExt`] does not.
pub trait LayoutModifiers: View + Sized {
    /// Force the wrapped subtree to lay out at a specific width-to-height
    /// ratio. Mirrors SwiftUI's `.aspectRatio(_:contentMode:)`.
    ///
    /// `mode = ContentMode::Fit` letterboxes — picks the largest rectangle
    /// of `ratio` that fits inside the proposed size. `ContentMode::Fill`
    /// covers — picks the smallest rectangle of `ratio` that covers the
    /// proposed size (overflow is the consumer's problem; pair with a
    /// scroll view or future `.clip_shape`).
    ///
    /// # Example
    ///
    /// ```ignore
    /// // 16:9 video preview that letterboxes inside its slot.
    /// VideoPreview::new().aspect_ratio(16.0 / 9.0, ContentMode::Fit)
    /// ```
    #[inline]
    fn aspect_ratio(self, ratio: f32, mode: ContentMode) -> AspectRatio<Self> {
        AspectRatio::new(self, ratio, mode)
    }

    /// Hide the wrapped subtree visually while preserving its layout footprint.
    ///
    /// When `hidden` is true, the subtree still measures and reserves space
    /// the same way it would if visible, but produces no render primitives
    /// and ignores user input. Mirrors SwiftUI's `.hidden()`. Use
    /// [`responsive_hidden`](Self::responsive_hidden) (or just an `if` in
    /// the view tree) when you also want the layout to collapse.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Reserves space for an avatar even before the URL has loaded.
    /// AvatarView::placeholder().hidden(loading_complete)
    /// ```
    #[inline]
    fn hidden(self, hidden: bool) -> Hidden<Self> {
        Hidden::new(self, hidden)
    }

    /// Reserve `length` pixels along `edge` and propagate the inset to descendants.
    ///
    /// The wrapped subtree is offered a proposal smaller by `length` along
    /// `edge`, the modifier reports its full size back to the parent (so the
    /// reserved region is not free space), and descendants observe the
    /// cumulative inset via `LayoutContext::safe_area_insets`.
    ///
    /// Use this to reserve room for a custom titlebar, system toolbar, or notch
    /// while letting deep descendants choose to respect (default) or paint
    /// behind it (with a future `.ignores_safe_area()` modifier). Mirrors the
    /// "reservation" half of SwiftUI's `safeAreaInset(edge:)`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// content.safe_area_inset(SafeAreaEdge::Top, 28.0)
    /// ```
    #[inline]
    fn safe_area_inset(self, edge: SafeAreaEdge, length: f32) -> SafeAreaInset<Self> {
        SafeAreaInset::new(self, edge, length)
    }

    /// Bias sibling paint and hit-test order within a layered parent.
    ///
    /// Layered parents (currently [`crate::component::layout::ZStack`]) sort
    /// their direct children by z-index when scheduling render and event
    /// passes. Higher z paints later (on top) and is hit-tested first; equal
    /// values preserve declaration order via stable sort. Non-layered parents
    /// (`VStack`, `HStack`, list-like containers) ignore this. Mirrors
    /// SwiftUI's `.zIndex(_:)` and CSS's `z-index`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// ZStack::new((
    ///     content,
    ///     Badge::new("PRO").z_index(10), // floats above siblings
    /// ))
    /// ```
    #[inline]
    fn z_index(self, value: i32) -> ZIndex<Self> {
        ZIndex::new(self, value)
    }

    /// Wrap in a frame with fixed size.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").frame_size(100.0, 50.0)
    /// ```
    #[inline]
    fn frame_size(self, width: f32, height: f32) -> Frame<Self> {
        Frame::new(self).size(width, height)
    }

    /// Wrap in a frame with fixed width.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").frame_width(200.0)
    /// ```
    #[inline]
    fn frame_width(self, width: f32) -> Frame<Self> {
        Frame::new(self).width(width)
    }

    /// Wrap in a frame with fixed height.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").frame_height(50.0)
    /// ```
    #[inline]
    fn frame_height(self, height: f32) -> Frame<Self> {
        Frame::new(self).height(height)
    }

    /// Wrap in a frame that fills the parent's resolved horizontal size.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").fill_width()
    /// ```
    #[inline]
    fn fill_width(self) -> Frame<Self> {
        Frame::new(self).fill_width()
    }

    /// Wrap in a frame that fills the parent's resolved vertical size.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").fill_height()
    /// ```
    #[inline]
    fn fill_height(self) -> Frame<Self> {
        Frame::new(self).fill_height()
    }

    /// Set a minimum width constraint.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").min_width(100.0)
    /// ```
    #[inline]
    fn min_width(self, min_width: f32) -> Frame<Self> {
        Frame::new(self).min_width(min_width)
    }

    /// Set a minimum height constraint.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").min_height(50.0)
    /// ```
    #[inline]
    fn min_height(self, min_height: f32) -> Frame<Self> {
        Frame::new(self).min_height(min_height)
    }

    /// Set a maximum width constraint.
    ///
    /// Caps the reported layout size. Does **not** clip rendering — children
    /// can draw past the bound. Use [`Self::clipped`] (or wrap in `ScrollView`
    /// for scroll + clip) when the child's draw output must be bounded too.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").max_width(200.0)
    /// ```
    #[inline]
    fn max_width(self, max_width: f32) -> Frame<Self> {
        Frame::new(self).max_width(max_width)
    }

    /// Set a maximum height constraint.
    ///
    /// Caps the reported layout size. Does **not** clip rendering — children
    /// can draw past the bound. Use [`Self::clipped`] (or wrap in `ScrollView`
    /// for scroll + clip) when the child's draw output must be bounded too.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").max_height(100.0)
    /// ```
    #[inline]
    fn max_height(self, max_height: f32) -> Frame<Self> {
        Frame::new(self).max_height(max_height)
    }

    /// Make this view shrinkable when overflow occurs.
    ///
    /// When the total size of children in a stack exceeds available space,
    /// shrinkable views can be compressed to fit, respecting the minimum size.
    ///
    /// # Arguments
    ///
    /// * `min_size` - The minimum size this view can shrink to
    ///
    /// # Example
    ///
    /// ```ignore
    /// // In a horizontal stack, this view can shrink to 50px minimum
    /// TextView::new("Long text...").shrinkable(50.0)
    /// ```
    #[inline]
    fn shrinkable(self, min_size: f32) -> Frame<Self> {
        Frame::new(self).shrinkable(min_size)
    }

    /// Make this view participate in stack main-axis growth.
    ///
    /// Flexible views receive a share of remaining space according to their
    /// priority. Equal-priority flexible views split remaining space equally.
    #[inline]
    fn flexible(self) -> Frame<Self> {
        Frame::new(self).flexibility(Flexibility::flexible())
    }

    /// Make this view flexible with a custom grow priority.
    #[inline]
    fn flexible_with_priority(self, priority: u8) -> Frame<Self> {
        Frame::new(self).flexibility(Flexibility::flexible_with_priority(priority))
    }

    /// Make this view grow with available space and shrink during overflow.
    #[inline]
    fn flexible_shrinkable(self, min_size: f32) -> Frame<Self> {
        Frame::new(self).flexible_shrinkable(min_size)
    }

    /// Make this view grow in a [`Flex`](crate::component::layout::Flex) parent.
    #[inline]
    fn flex_grow(self, grow: f32) -> FlexItem<Self> {
        FlexItem::new(self, crate::layout::FlexItemStyle::default().grow(grow))
    }

    /// Make this view shrink in a [`Flex`](crate::component::layout::Flex) parent.
    #[inline]
    fn flex_shrink(self, shrink: f32) -> FlexItem<Self> {
        FlexItem::new(self, crate::layout::FlexItemStyle::default().shrink(shrink))
    }

    /// Set this view's flex basis in a [`Flex`](crate::component::layout::Flex) parent.
    #[inline]
    fn flex_basis(self, basis: Length) -> FlexItem<Self> {
        FlexItem::new(self, crate::layout::FlexItemStyle::default().basis(basis))
    }

    /// Set grow, shrink, and basis in one call.
    ///
    /// Honored by [`Flex`](crate::component::layout::Flex) as well as
    /// [`HStack`](crate::component::layout::HStack) /
    /// [`VStack`](crate::component::layout::VStack) — stacks auto-detect
    /// flex-marked children and distribute grow/shrink without requiring
    /// `.overflow_shrink()` on the parent. Siblings without `.flex(...)`
    /// stay rigid (Flutter's "rigid by default" model).
    ///
    /// See [`HStack`](crate::component::layout::HStack)'s docs for the
    /// full layout model and the alternative
    /// [`expanded`](Self::expanded) shorthand.
    #[inline]
    fn flex(self, grow: f32, shrink: f32, basis: Length) -> FlexItem<Self> {
        FlexItem::new(self, crate::layout::FlexItemStyle::new(grow, shrink, basis))
    }

    /// Flutter's `Expanded(child)` — child fills its allocated main-axis
    /// space inside an HStack/VStack/Flex parent. Multiple `.expanded()`
    /// siblings share remaining space evenly (1:1 grow ratio).
    ///
    /// Shortcut for `.flex(1.0, 1.0, Length::Px(0.0))`.
    #[inline]
    fn expanded(self) -> FlexItem<Self> {
        self.flex(1.0, 1.0, Length::Px(0.0))
    }

    /// Participate in flex layout with a responsive [`FlexItemStyle`].
    ///
    /// The style resolves at layout time against the nearest
    /// [`ResponsiveContainer`](crate::component::layout::ResponsiveContainer)
    /// — analogous to CSS container queries on flex properties. Use this
    /// when only flex grow/shrink/basis differ across breakpoints; reach for
    /// `ContainerQuery` only if the structure itself changes.
    #[inline]
    fn flex_responsive(
        self,
        spec: Responsive<crate::layout::FlexItemStyle>,
    ) -> ResponsiveFlexItem<Self> {
        ResponsiveFlexItem::new(self, spec)
    }

    /// Force the view to use its ideal size instead of expanding.
    ///
    /// This is useful when a view would normally expand to fill available
    /// space, but you want it to only take the space it needs.
    ///
    /// # Example
    ///
    /// ```ignore
    /// RectView::new()
    ///     .fill(Color::BLUE)
    ///     .overlay(TextView::new("Hello"))
    ///     .fixed_size()
    /// ```
    #[inline]
    fn fixed_size(self) -> FixedSize<Self> {
        FixedSize::new(self)
    }

    /// Force the view to use its ideal width, but allow height to expand.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("A long line of text")
    ///     .fixed_size_horizontal()
    /// ```
    #[inline]
    fn fixed_size_horizontal(self) -> FixedSize<Self> {
        FixedSize::horizontal(self)
    }

    /// Force the view to use its ideal height, but allow width to expand.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Multi\nline\ntext")
    ///     .fixed_size_vertical()
    /// ```
    #[inline]
    fn fixed_size_vertical(self) -> FixedSize<Self> {
        FixedSize::vertical(self)
    }

    /// Add uniform padding on all sides.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").padding(8.0)
    /// ```
    #[inline]
    fn padding(self, padding: f32) -> Padding<Self> {
        Padding::new(self, padding)
    }

    /// Add padding with custom insets.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").padding_insets(EdgeInsets::new(8.0, 16.0, 8.0, 16.0))
    /// ```
    #[inline]
    fn padding_insets(self, insets: EdgeInsets) -> Padding<Self> {
        Padding::with_insets(self, insets)
    }

    /// Apply a frame whose constraints resolve from responsive values.
    #[inline]
    fn responsive_frame(self, spec: ResponsiveFrameSpec) -> ResponsiveFrame<Self> {
        ResponsiveFrame::new(self, spec)
    }

    /// Apply padding whose insets resolve from responsive values.
    #[inline]
    fn responsive_padding(
        self,
        padding: impl Into<Responsive<EdgeInsets>>,
    ) -> ResponsivePadding<Self> {
        ResponsivePadding::new(self, padding.into())
    }

    /// Hide this view when a responsive boolean resolves to true.
    #[inline]
    fn responsive_hidden(self, hidden: impl Into<Responsive<bool>>) -> ResponsiveHidden<Self> {
        ResponsiveHidden::new(self, hidden.into())
    }

    /// Add symmetric horizontal and vertical padding.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").padding_symmetric(16.0, 8.0)
    /// ```
    #[inline]
    fn padding_symmetric(self, horizontal: f32, vertical: f32) -> Padding<Self> {
        Padding::symmetric(self, horizontal, vertical)
    }

    /// Add horizontal padding only.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").padding_horizontal(16.0)
    /// ```
    #[inline]
    fn padding_horizontal(self, padding: f32) -> Padding<Self> {
        Padding::horizontal(self, padding)
    }

    /// Add vertical padding only.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextView::new("Hello").padding_vertical(8.0)
    /// ```
    #[inline]
    fn padding_vertical(self, padding: f32) -> Padding<Self> {
        Padding::vertical(self, padding)
    }

    /// Override the horizontal alignment guide for this view.
    ///
    /// This allows customizing where the alignment guide is positioned for
    /// a specific horizontal alignment. Only affects how parent containers
    /// position this view when using that alignment.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Move the leading guide to 25% of the view width
    /// TextView::new("Indented")
    ///     .alignment_guide_h(HorizontalAlignment::Leading, GuideValue::Fraction(0.25))
    ///
    /// // Offset from the default position
    /// RectView::new()
    ///     .alignment_guide_h(HorizontalAlignment::Center, GuideValue::Offset(10.0))
    /// ```
    #[inline]
    fn alignment_guide_h(
        self,
        alignment: HorizontalAlignment,
        value: impl Into<GuideValue>,
    ) -> AlignmentGuide<Self> {
        AlignmentGuide::horizontal(self, alignment, value)
    }

    /// Override the vertical alignment guide for this view.
    ///
    /// This allows customizing where the alignment guide is positioned for
    /// a specific vertical alignment. Only affects how parent containers
    /// position this view when using that alignment.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Move the top guide down by 10 points
    /// RectView::new()
    ///     .alignment_guide_v(VerticalAlignment::Top, GuideValue::Offset(10.0))
    ///
    /// // Set the center guide to 1/3 of the height
    /// TextView::new("Offset center")
    ///     .alignment_guide_v(VerticalAlignment::Center, GuideValue::Fraction(0.33))
    /// ```
    #[inline]
    fn alignment_guide_v(
        self,
        alignment: VerticalAlignment,
        value: impl Into<GuideValue>,
    ) -> AlignmentGuide<Self> {
        AlignmentGuide::vertical(self, alignment, value)
    }
}

impl<V: View + Sized> LayoutModifiers for V {}
