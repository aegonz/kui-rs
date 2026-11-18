//! Component system for declarative UI.
//!
//! This module provides the core abstractions for building declarative UI:
//!
//! - [`View`]: Lightweight, immutable descriptions of UI
//! - [`Element`]: Long-lived, stateful backing for Views
//! - [`ViewTuple`]: Compose multiple views for layout containers
//!
//! # Architecture
//!
//! ```text
//! Application State
//!        │
//!        ▼
//! view() -> View Tree (lightweight descriptions)
//!        │
//!        ▼
//! Reconciler (diffs View trees)
//!        │
//!        ▼
//! Element Tree (stateful, persists across updates)
//!        │
//!        ├── layout() - measure pass
//!        ├── layout_children() - position pass
//!        └── render() - render pass
//!        │
//!        ▼
//! Render Primitives
//! ```
//!
//! # View vs Element
//!
//! The key insight is separating "what to render" (View) from "how to render it" (Element):
//!
//! | Aspect | View | Element |
//! |--------|------|---------|
//! | Lifetime | Temporary, rebuilt on state change | Long-lived, persists |
//! | State | None (immutable) | Holds computed layout, caches |
//! | Memory | Cheap, stack-allocated | May allocate for children |
//! | Purpose | Describe intent | Execute rendering |
//!
//! # Example
//!
//! ```ignore
//! use kui::component::{View, Empty};
//! use kui::component::primitives::{RectView, TextView};
//!
//! // Views are cheap descriptions
//! let background = RectView::filled(Color::BLUE);
//! let label = TextView::new("Hello").color(Color::WHITE);
//!
//! // Empty is useful for conditional rendering
//! let maybe_content = if show { TextView::new("Content") } else { Empty };
//! ```

pub(crate) mod context;
pub mod data;
mod dirty;
pub mod interactive;
pub mod key;
pub mod layout;
mod lifecycle;
mod memo;
mod modifiers;
pub mod primitives;
pub(crate) mod retained;
mod services;
mod theme_provider;
mod traits;
mod view_tuple;

pub use key::Key;

// Re-export core traits
pub use context::{BuildContext, LayoutContext, LayoutCtx, RebuildCause};
pub(crate) use dirty::uncovered_paint_marks;
pub use dirty::{DirtyFlags, DirtyKind};
pub use lifecycle::{ElementNode, ElementTree};
pub use modifiers::{
    AnimationModifiers, InteractionModifiers, LayoutModifiers, ViewExt, VisualModifiers,
};
pub use retained::RetainedRemovals;
pub use services::ComponentServices;
pub use theme_provider::{ThemeProvider, ThemeProviderElement};
#[cfg(feature = "metrics")]
pub(crate) use traits::OsStamp;
pub(crate) use traits::TranslatedSubtree;
pub use traits::{
    Accessible, AnyElement, AnyView, CommandContext, CommandProvider, Element, EventCapture,
    EventContext, EventDisposition, EventFocus, EventHandler, EventInvalidation, EventOutcome,
    EventPhase, EventTimestamp, FocusReason, Focusable, InputEvent, LayoutGuide, Lifecycle,
    OverlayProvider, OverlayProviderRegistry, PointerGestureEvent, PointerGesturePhase,
    PointerSignalEvent, RebuildOutcome, ScrollReveal, View,
};
pub use view_tuple::ViewTuple;

// Re-export data components at the component level for convenience
pub use data::{
    ForEach, ForEachElement, If, IfElement, SceneScope, SceneScopeElement, SceneSwitch,
    SceneSwitchElement, StaticSceneScope, if_then,
};

// Re-export primitive views at the component level for convenience
pub use primitives::{
    CanvasElement, CanvasView, CircleElement, CircleView, Empty, EmptyElement, GraphicElement,
    GraphicView, ImageElement, ImageView, InputFilter, LineElement, LineView, RectElement,
    RectView, SvgElement, SvgView, SymbolEffect, SymbolElement, SymbolView, TextElement, TextField,
    TextFieldElement, TextFieldEscapeBehavior, TextFieldStyle, TextView, TruncatingText,
    TruncatingTextElement, truncating_text_with_tooltip,
};

// Re-export layout containers at the component level for convenience
pub use layout::{
    AnimatedOpacity, AnimatedOpacityElement, AnimationElement, AnimationModifier,
    AnimationPolicyElement, AnimationPolicyProvider, Background, BackgroundElement, FixedSize,
    FixedSizeElement, Flex, FlexElement, FlexItem, FlexItemElement, Frame, FrameElement, HStack,
    HStackElement, Opacity, OpacityElement, Overlay, OverlayElement, Padding, PaddingElement,
    ResponsiveContainer, ResponsiveContainerElement, ResponsiveFlexItem, ResponsiveFlexItemElement,
    ResponsiveFrame, ResponsiveFrameElement, ResponsiveHidden, ResponsiveHiddenElement,
    ResponsivePadding, ResponsivePaddingElement, Spacer, SpacerElement, ToolbarLayout,
    ToolbarLayoutElement, TransactionElement, TransactionModifier, TransformEffect,
    TransformEffectElement, TransitionElement, TransitionView, VStack, VStackElement, ViewThatFits,
    ViewThatFitsElement, ZStack, ZStackElement,
};

// Re-export interactive components at the component level for convenience
pub use interactive::{
    AutoFocus, AutoFocusElement, Clickable, ClickableElement, CursorArea, CursorAreaElement,
    FocusShortcut, FocusShortcutElement, Hoverable, HoverableElement, KeyboardCommand,
    KeyboardCommandElement, Pressable, PressableElement,
};

// Re-export memoization wrapper
pub use memo::{Memo, MemoElement};
