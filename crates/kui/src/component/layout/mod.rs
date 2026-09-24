//! Layout container components.
//!
//! This module provides the core layout containers for arranging views:
//!
//! - [`VStack`] - Vertical arrangement (top to bottom)
//! - [`HStack`] - Horizontal arrangement (left to right)
//! - [`ZStack`] - Layered arrangement (back to front)
//! - [`Spacer`] - Flexible space that expands to fill
//! - [`Frame`] - Explicit sizing constraints
//! - [`Padding`] - Add padding around content
//! - [`Background`] - Place a view behind content
//! - [`Overlay`] - Place a view on top of content
//! - [`Clipped`] - Clip child rendering to the wrapper's bounds
//!
//! # Layout Algorithm
//!
//! Layout uses a 3-pass bidirectional algorithm (SwiftUI-style):
//!
//! 1. **Propose down**: Parent proposes size to children
//! 2. **Report up**: Children report their actual size needs
//! 3. **Position down**: Parent assigns final positions
//!
//! # Example
//!
//! ```ignore
//! use kui::component::layout::*;
//! use kui::component::primitives::*;
//!
//! VStack::new((
//!     TextView::new("Header").bold(),
//!     HStack::new((
//!         RectView::filled(Color::RED).size(50.0, 50.0),
//!         Spacer::default(),
//!         RectView::filled(Color::BLUE).size(50.0, 50.0),
//!     )).spacing(8.0),
//! ))
//! .spacing(16.0)
//! .padding(12.0)
//! ```

mod accessibility_modifier;
mod alignment_guide;
mod animation;
mod aspect_ratio;
mod behavior;
pub mod cache;
mod clipped;
mod content_shape;
mod custom;
mod divider;
mod effects;
mod fixed_size;
mod flex;
mod frame;
mod geometry_reader;
mod grid;
mod hstack;
mod keyed_modifier;
mod layers;
mod lazy_grid;
mod padding;
mod responsive;
mod safe_area;
mod spacer;
mod stack;
mod styling_scope;
mod toolbar;
mod vstack;
mod wrap;
mod z_index;
mod zstack;

pub use accessibility_modifier::{AccessibilityModifier, AccessibilityModifierElement};
pub use alignment_guide::{AlignmentGuide, AlignmentGuideElement, AlignmentGuideOverride};
pub(crate) use animation::transition_transaction;
pub use animation::{
    AnimationElement, AnimationModifier, AnimationPolicyElement, AnimationPolicyProvider,
    MatchedGeometryEffect, MatchedGeometryElement, TransactionElement, TransactionModifier,
    TransformEffect, TransformEffectElement, TransitionElement, TransitionView,
};
pub use aspect_ratio::{AspectRatio, AspectRatioElement, ContentMode};
pub use behavior::{
    AllowsHitTesting, AllowsHitTestingElement, Disabled, DisabledElement, Hidden, HiddenElement,
};
pub use clipped::{Clipped, ClippedElement};
pub use content_shape::{ContentShape, ContentShapeElement, HitShape};
pub use custom::{CustomLayout, CustomLayoutElement};
pub use divider::{Divider, DividerElement};
pub use effects::{
    AnimatedOpacity, AnimatedOpacityElement, Blur, BlurElement, CompositingGroup,
    CompositingGroupElement, DrawingGroup, DrawingGroupElement, Mask, MaskElement, Opacity,
    OpacityElement, ShaderEffect, ShaderEffectElement, Shadowed, ShadowedElement,
};
pub use fixed_size::{FixedSize, FixedSizeElement};
pub use flex::{
    Flex, FlexElement, FlexItem, FlexItemElement, ResponsiveFlexItem, ResponsiveFlexItemElement,
};
pub use frame::{Frame, FrameElement, FrameSize};
pub use geometry_reader::{GeometryProxy, GeometryReader, GeometryReaderElement};
pub use grid::{Grid, GridArea, GridElement, Track};
pub use hstack::{HStack, HStackElement};
pub use keyed_modifier::{KeyedView, KeyedViewElement};
pub use layers::{Background, BackgroundElement, Overlay, OverlayElement};
pub use lazy_grid::{GridItem, LazyVGrid, LazyVGridElement};
pub use padding::{Padding, PaddingElement};
pub use responsive::{
    ContainerQuery, ContainerQueryElement, ResponsiveContainer, ResponsiveContainerElement,
    ResponsiveFrame, ResponsiveFrameElement, ResponsiveHidden, ResponsiveHiddenElement,
    ResponsivePadding, ResponsivePaddingElement, ViewThatFits, ViewThatFitsElement,
};
pub use safe_area::{SafeAreaEdge, SafeAreaInset, SafeAreaInsetElement};
pub use spacer::{Spacer, SpacerElement};
pub use stack::{StackElement, StackLayout, StackOverflowBehavior};
pub use styling_scope::{FontScope, FontScopeElement, StylingScope, StylingScopeElement};
pub use toolbar::{ToolbarLayout, ToolbarLayoutElement};
pub use vstack::{VStack, VStackElement};
pub use wrap::{Wrap, WrapAlignment, WrapCrossAlignment, WrapElement};
pub use z_index::{ZIndex, ZIndexElement};
pub use zstack::{ZStack, ZStackElement};
