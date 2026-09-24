//! # kui - A Modern Rust UI Framework
//!
//! kui is a retained-mode UI framework built on [winit] and [wgpu], designed
//! for high-performance desktop applications with multi-window support.
//!
//! ## Features
//!
//! - **Multi-window support**: Each window is independent with its own render surface
//! - **Modern GPU rendering**: Built on wgpu with Vulkan/Metal backends
//! - **Async architecture**: Tokio-based async runtime for non-blocking operations
//! - **Event-driven**: Clean separation between OS events and business logic
//!
//! ## Architecture
//!
//! See `architecture.md` in the repository root for a contributor-oriented
//! guide to the view, element, event, reactive, overlay, and render pipelines.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                               kui                                       │
//! │                                                                         │
//! │  ┌─────────────┐  ┌─────────────┐  ┌─────────────┐  ┌─────────────┐    │
//! │  │     app     │  │   window    │  │  graphics   │  │    input    │    │
//! │  │             │  │             │  │             │  │             │    │
//! │  │ - App       │  │ - Session   │  │ - Graphics  │  │ - Mouse     │    │
//! │  │ - Runtime   │  │ - Options   │  │   Context   │  │ - Keyboard  │    │
//! │  │ - EventLoop │  │ - Control   │  │ - Surface   │  │ - Modifiers │    │
//! │  └─────────────┘  └─────────────┘  └─────────────┘  └─────────────┘    │
//! │                                                                         │
//! │  ┌───────────────────────────────────────────────────────────────────┐  │
//! │  │                            event                                  │  │
//! │  │                                                                   │  │
//! │  │  AppEvent: WindowCreated, Resized, Mouse, Keyboard, Exiting       │  │
//! │  │  AppCommand: OpenWindow, CloseWindow, FocusWindow, Redraw         │  │
//! │  │  EventChannels: Bidirectional async communication                 │  │
//! │  │                                                                   │  │
//! │  └───────────────────────────────────────────────────────────────────┘  │
//! │                                                                         │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! ## Quick Start
//!
//! ```ignore
//! use kui::{
//!     App, Empty, WindowInstancePolicy, WindowOpenRequest, WindowOptions,
//! };
//!
//! fn main() {
//!     App::new()
//!         .window_scene("main", WindowInstancePolicy::Singleton, |_session| Empty)
//!         .open_initial_window(WindowOpenRequest::new(
//!             "main",
//!             WindowOptions::new("My Application").size(1280, 720),
//!         ))
//!         .run();
//! }
//! ```
//!
//! ## Modules
//!
//! | Module | Description |
//! |--------|-------------|
//! | [`app`] | Application lifecycle, builder, and orchestration |
//! | [`window`] | Window session control, options, and snapshots |
//! | [`graphics`] | GPU context, surfaces, and rendering infrastructure |
//! | [`input`] | Input event types (mouse, keyboard, etc.) |
//! | [`event`] | Event/command system for thread communication |
//! | [`event_system`] | In-window dispatch order and event-system invariants |
//! | [`scene`] | Stable scene identity for contextual command routing |
//! | [`view_host`] | View host, plugin registry, and message bus |
//! | [`damage`] | Damage tracking for partial repaint decisions |
//!
//! ## Thread Model
//!
//! kui uses a dual-thread architecture:
//!
//! - **Main Thread**: Runs the winit event loop (required by OS)
//!   - Handles window creation/destruction
//!   - Processes OS events
//!   - Manages GPU surfaces
//!
//! - **Async Runtime** (Tokio): Handles application logic
//!   - Receives events from main thread
//!   - Processes business logic asynchronously
//!   - Sends commands back to main thread
//!
//! Communication uses async MPSC channels with the following flow:
//!
//! ```text
//! Main Thread ──── AppEvent ────► Async Runtime
//! Main Thread ◄─── AppCommand ─── Async Runtime
//! ```
//!
//! ## GPU Features
//!
//! kui automatically requests modern GPU features when available:
//!
//! - **IMMEDIATES**: Push constants for efficient per-draw data
//! - **SHADER_F16**: Half-precision floats for performance
//! - **PIPELINE_CACHE**: Faster shader compilation (Vulkan)
//! - **DUAL_SOURCE_BLENDING**: Advanced UI blending effects
//!
//! Features are requested but gracefully degraded if unavailable.
//!
//! ## Color Scheme
//!
//! The default color scheme uses [Catppuccin Mocha](https://catppuccin.com/),
//! a soothing dark palette suitable for extended use sessions.
//!
//! [winit]: https://docs.rs/winit
//! [wgpu]: https://docs.rs/wgpu

// Make `kui::` paths resolve inside this crate so the kui-macros derive
// can emit absolute paths like `::kui::Animatable` that work both in
// downstream crates and in our own tests.
extern crate self as kui;

// Audit E7: the lib-test binary runs under the counting allocator so the
// in-tree alloc-budget assertions (E6 batching path, E7 structural hash,
// pop_clip pooling, SceneScope/ReactiveScope quiet rebuilds, …) measure real
// deltas instead of passing vacuously against never-incremented
// counters. Those tests snapshot the THREAD-LOCAL counters
// (`alloc_counter::thread_snapshot`), which stay exact under the
// parallel test runner. Library consumers are unaffected: `cfg(test)`
// scopes this to kui's own unit-test binary, and installation remains
// each binary's choice (benches and kui-perf-harness install their own).
#[cfg(test)]
#[global_allocator]
static TEST_ALLOCATOR: alloc_counter::SystemCountingAllocator =
    alloc_counter::SystemCountingAllocator::system();

// Module declarations
pub mod accessibility;
pub mod alloc_counter;
pub mod animation;
pub mod app;
mod command;
pub mod component;
pub mod composites;
pub mod damage;
#[cfg(feature = "devtools")]
pub mod devtools;
pub mod environment;
pub mod event;
pub mod forms;
pub mod gesture;
pub mod graphic;
pub mod graphics;
pub mod icon;
pub mod icon_compiler;
pub mod image;
pub mod input;
pub mod interaction;
pub mod layout;
pub mod lifecycle;
pub mod metrics;
pub mod overlay;
pub mod profile;
pub mod reactive;
pub mod reconciler;
pub mod render;
pub mod responsive;
pub mod scene;
pub mod scheduler;
pub mod spatial;
pub mod state;
pub mod style;
pub mod svg;
pub mod text;
pub mod view_host;
pub mod window;

/// Shared test fixture for the per-window redraw plumbing.
///
/// Exposes `TestRedrawHarness` to downstream test crates that enable
/// the `testing` feature on their `[dev-dependencies]` entry; otherwise
/// kept internal under `#[cfg(test)]`. See plan A11.
#[cfg(any(test, feature = "testing"))]
pub mod test_redraw;

mod preview_kit;
/// Component preview registry types — paired with the `#[kui::preview]`
/// attribute macro re-exported at the crate root. See [`preview_kit`] for
/// the full module docs.
pub mod preview {
    pub use crate::preview_kit::{PreviewEntry, PreviewFactory, make_preview_view};
}
/// `#[kui::preview]` attribute macro. Tags a `View`-returning function as
/// a preview and emits a `pub static <NAME>_PREVIEW: PreviewEntry` next
/// to it. See [`preview`] module for the registry types.
pub use kui_macros::preview;

pub mod prelude;

/// The element/addon-author prelude.
///
/// Retained-side machinery for custom [`Element`](component::Element)
/// implementations, reconciler integration, and event plumbing. App
/// authors want [`prelude`](crate::prelude) instead (audit C-026 split).
pub mod element_prelude {
    pub use crate::App;
    pub use crate::component::primitives::{Empty, GraphicView, ImageView, RectView, SymbolView};
    pub use crate::component::{
        AnimationModifiers, AnyElement, AnyView, BuildContext, DirtyFlags, Element, EventCapture,
        EventContext, EventDisposition, EventFocus, EventInvalidation, EventOutcome, EventPhase,
        EventTimestamp, FocusReason, InputEvent, InteractionModifiers, LayoutContext,
        LayoutModifiers, RetainedRemovals, SceneScope, SceneSwitch, View, ViewExt, ViewTuple,
        VisualModifiers,
    };
    pub use crate::environment::{Environment, KuiControlTheme};
    pub use crate::input::{CursorStyle, MouseButton};
    pub use crate::interaction::{ElementId, FocusBehavior, FocusRestorePolicy};
    pub use crate::layout::{
        Align, Align2, Axis, CornerRadii, EdgeInsets, Flexibility, Point, Rect, Size,
        SizeConstraint, Transform2D,
    };
    pub use crate::lifecycle::MountContext;
    pub use crate::reactive::{DirtyRegistry, ReactiveContext, ReactiveValue};
    pub use crate::reconciler::Reconciler;
    pub use crate::render::{BoxStyle, RenderContext};
    pub use crate::style::{Color, Stroke, TextStyle};
}

/// Canonical imports for custom component and element authors.
///
/// Application code can continue using the ergonomic top-level component
/// exports. Code that implements new [`component::View`] or
/// [`component::Element`] types should import from this module so the public
/// authoring surface stays explicit and reviewable.
pub mod component_author {
    pub use crate::accessibility::{
        AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
    };
    pub use crate::animation::{
        Animatable, AnimatableData, AnimatablePair, AnimatedSignal, AnimatedSlot, AnimationChannel,
        AnimationClock, AnimationPolicy, AnimationSpec, AnimationSpecError, AnimationStep,
        BlurAmount, CubicBezier, Curve, DecaySolver, Edge, FakeAnimationClock, Keyframe,
        KeyframeInterpolation, Keyframes, MatchedGeometryKey, MatchedGeometryNamespace,
        MatchedGeometryRegistry, MatchedGeometryRole, Spring, SystemAnimationClock, Transaction,
        Transition, TransitionEffect, TransitionPhase, TransitionScale, with_animation,
        with_transaction,
    };
    pub use crate::component::{
        AnimationModifiers, AnyElement, AnyView, BuildContext, DirtyFlags, Element, EventCapture,
        EventContext, EventDisposition, EventFocus, EventInvalidation, EventOutcome, EventPhase,
        EventTimestamp, FocusReason, InputEvent, InteractionModifiers, LayoutContext,
        LayoutModifiers, RetainedRemovals, View, ViewExt, VisualModifiers,
    };
    pub use crate::environment::{
        AnyThemeController, ControlSize, Density, Environment, KuiControlTheme, SystemColorScheme,
        ThemeController, ThemeMode, ThemeSelection,
    };
    pub use crate::gesture::{DragPhase, Gesture, PressPhase};
    pub use crate::graphic::{
        GraphicDocument, GraphicError, GraphicFit, GraphicIntent, GraphicQuality, GraphicRenderPlan,
    };
    pub use crate::icon::{
        IconError, Symbol, SymbolDocument, SymbolLayer, SymbolPalette, SymbolRole, SymbolVariant,
        SymbolVariantKind, SymbolWeight,
    };
    pub use crate::icon_compiler::{
        CompiledIconAsset, CompiledIconLayer, CompiledIconVariant, IconAssetError,
        IconCompilerError, compile_icon_document, compile_svg_icon,
    };
    pub use crate::image::{ImageDocument, ImageError, ImageFit, ImageSampling, ImageVariant};
    pub use crate::input::{
        CursorStyle, Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey,
        PhysicalKeyCode, ScrollDelta, TouchPhase,
    };
    pub use crate::interaction::{
        ElementId, FocusBehavior, FocusIndicatorPolicy, FocusRestorePolicy,
    };
    pub use crate::layout::{
        Align, Align2, AlignContent, AlignItems, Axis, CornerRadii, EdgeInsets, FlexDirection,
        FlexItemStyle, FlexWrap, Flexibility, GuideValue, HorizontalAlignment, JustifyContent,
        Length, Point, Rect, Size, VerticalAlignment,
    };
    pub use crate::lifecycle::{
        CancellableTask, CancellationToken, MountContext, RuntimeContext, TaskGroup, TaskHandle,
        TaskOutcome, TaskReport, TaskShutdownReport,
    };
    pub use crate::overlay::OverlayRequest;
    pub use crate::reactive::{DirtyRegistry, ReactiveContext, ReactiveValue};
    pub use crate::reconciler::Reconciler;
    pub use crate::render::{
        BlendMode, BoxStyle, Primitive, RenderContext, Scene, SceneLayer, SceneNode, ScenePaint,
        ShapeBuilder, VectorSupersamplingPolicy,
    };
    pub use crate::responsive::{
        ContainerMetrics, Responsive, ResponsiveCondition, ResponsiveFrameSpec, StyleContext,
        ViewportMetrics,
    };
    pub use crate::state::{Binding, Observable, Signal, StateRef};
    pub use crate::style::{Color, DashPattern, LineCap, LineJoin, LineStyle, Stroke, TextStyle};
    pub use crate::svg::{SvgDocument, SvgError};
}

// Primary API re-exports
//
// These types form the main public API for creating and running kui applications.

/// The main application builder and runner.
///
/// See [`app::App`] for full documentation.
pub use app::App;

/// Input types for handling user interactions.
///
/// See the [`input`] module for full documentation.
pub use input::{
    Command, CommandBinding, CommandDescriptor, CommandModalPolicy, CommandScope, CommandSnapshot,
    CommandState, Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey,
    PhysicalKeyCode, ScrollDelta, Shortcut, ShortcutKey, TouchPhase,
};

/// AnimationSpec primitives layered on the per-window scheduler binding.
pub use animation::{
    Animatable, AnimatableData, AnimatablePair, AnimatedSignal, AnimatedSlot, AnimationChannel,
    AnimationClock, AnimationPolicy, AnimationSpec, AnimationSpecError, AnimationStep, BlurAmount,
    CubicBezier, Curve, DecaySolver, Edge, FakeAnimationClock, Keyframe, KeyframeInterpolation,
    Keyframes, MatchedGeometryKey, MatchedGeometryNamespace, MatchedGeometryRegistry,
    MatchedGeometryRole, PhaseAnimator, PhaseAnimatorState, Spring, SystemAnimationClock,
    Transaction, Transition, TransitionEffect, TransitionPhase, TransitionScale, with_animation,
    with_transaction,
};

/// Window identification and configuration.
///
/// See the [`window`] module for full documentation.
pub use window::{
    GlobalFocusedElement, LatencyProfile, WindowController, WindowError, WindowHandle,
    WindowInstancePolicy, WindowKind, WindowLogicalSize, WindowMonitorIdentity, WindowOpenRequest,
    WindowOptions, WindowPhysicalPosition, WindowPhysicalSize, WindowPlacement, WindowPosition,
    WindowPresentation, WindowSessionContext, WindowSessionId, WindowSessionListSnapshot,
    WindowSessionSnapshot, current_window_session, focused_element_globally,
};

/// View container for UI management.
///
/// See the [`view_host`] module for full documentation.
pub use view_host::{ViewContainer, ViewFactory};

/// Scene identity for contextual command routing.
pub use scene::SceneId;

/// Layout types for geometry and positioning.
///
/// See the [`layout`] module for full documentation.
pub use layout::{
    Align, Align2, AlignContent, AlignItems, Axis, CornerRadii, EdgeInsets, FlexDirection,
    FlexItemStyle, FlexWrap, Flexibility, JustifyContent, Length, Point, Rect, Size,
    SizeConstraint,
};

/// Styling types for colors and strokes.
///
/// See the [`style`] module for full documentation.
pub use style::{
    Color, DashPattern, GradientStop, LineCap, LineJoin, LineStyle, Paint, RadialSize, Shadow,
    Stroke, TextStyle, UnitPoint,
};

/// Native symbol documents for UI chrome icons.
pub use icon::{
    IconError, Symbol, SymbolDocument, SymbolLayer, SymbolPalette, SymbolRole, SymbolVariant,
    SymbolVariantKind, SymbolWeight,
};

/// Static vector graphic documents.
pub use graphic::{
    GraphicDocument, GraphicError, GraphicFit, GraphicIntent, GraphicQuality, GraphicRenderPlan,
};

/// Static bitmap image documents.
pub use image::{ImageDocument, ImageError, ImageFit, ImageSampling, ImageVariant};

/// Compiled native icon assets and compiler/load errors.
pub use icon_compiler::{
    CompiledIconAsset, CompiledIconLayer, CompiledIconVariant, IconAssetError, IconCompilerError,
    compile_icon_document, compile_svg_icon,
};

/// Render primitives and context.
///
/// See the [`render`] module for full documentation.
pub use render::{
    BlendMode, BoxStyle, Layer, LayerContent, LayerDiffStats, LayerTreeDiffer, Primitive, Scene,
    SceneLayer, SceneNode, ScenePaint, ShapeBuilder, VectorSupersamplingPolicy,
};

/// Environment and theming.
///
/// See the [`environment`] module for full documentation.
pub use environment::{
    AnyThemeController, ControlSize, Density, Environment, KuiControlTheme, SystemColorScheme,
    ThemeController, ThemeMode, ThemeResolver, ThemeSelection,
};

/// Component system for declarative UI.
///
/// See the [`component`] module for full documentation.
pub use component::{
    AnimatedOpacity, AnyElement, AnyView, AutoFocus, BuildContext, CanvasView, CircleView,
    Clickable, CommandContext, ContainerQuery, CursorArea, DirtyFlags, Element, Empty,
    EventCapture, EventDisposition, EventFocus, EventInvalidation, EventOutcome, Flex, FlexElement,
    FlexItem, FlexItemElement, FocusReason, FocusShortcut, ForEach, Frame, GraphicView, HStack,
    Hoverable, If, ImageView, InputEvent, Key as ViewKey, KeyboardCommand, LayoutContext, LineView,
    Opacity, Padding, PointerGestureEvent, PointerGesturePhase, PointerSignalEvent, Pressable,
    RectView, ResponsiveContainer, ResponsiveFlexItem, ResponsiveFrame, ResponsiveHidden,
    ResponsivePadding, SceneScope, SceneSwitch, Spacer, StaticSceneScope, SvgView, SymbolEffect,
    SymbolView, TextField, TextFieldEscapeBehavior, TextFieldStyle, TextView, ThemeProvider,
    ThemeProviderElement, ToolbarLayout, ToolbarLayoutElement, TruncatingText, VStack, View,
    ViewExt, ViewThatFits, ViewTuple, ZStack, truncating_text_with_tooltip,
};

/// Modifier sub-traits — import all four (or `use kui::prelude::*;`) to call
/// the corresponding fluent methods on any [`View`].
pub use component::{AnimationModifiers, InteractionModifiers, LayoutModifiers, VisualModifiers};

/// Responsive metrics and typed conditions.
pub use responsive::{
    ContainerMetrics, Responsive, ResponsiveCondition, ResponsiveFrameSpec, StyleContext,
    ViewportMetrics,
};

/// Parsed static SVG documents and SVG errors.
pub use svg::{SvgDocument, SvgError};

/// Focus management primitives.
pub use interaction::{
    FocusBehavior, FocusDirection, FocusDomain, FocusIndicatorPolicy, FocusManager,
    FocusRestorePolicy, FocusedElement,
};

/// Accessibility primitives and AccessKit integration types.
pub use accessibility::{
    AccessKitWinitAdapter, AccessibilityAction, AccessibilityNode, AccessibilityRole,
    AccessibilityState,
};

/// Additional component types.
pub use component::data::{
    DynForEach, DynTabContainer, DynView, SceneScopeElement, SceneSwitchElement,
};

/// State management for reactive UI.
///
/// See the [`state`] module for full documentation.
pub use state::{Binding, Observable, Signal, StateRef, StateStorage};

/// Reactive state with dependency tracking.
///
/// See the [`reactive`] module for full documentation.
pub use reactive::{DirtyRegistry, ReactiveContext, ReactiveValue};

/// View reconciliation for efficient updates.
///
/// See the [`reconciler`] module for full documentation.
pub use reconciler::Reconciler;

/// Overlay system for modals, popups, and tooltips.
///
/// Toast notifications now live in the dedicated `kui-notifications` crate;
/// see its docs for OS-routed and in-app rendering.
pub use overlay::{
    Modal, ModalElement, OverlayDismissCallback, OverlayId, OverlayKind, OverlayRequest,
    OverlayRequestKey, OverlayShowOptions, OverlayViewFactory, Placement, Popup, PopupElement,
    Tooltip, TooltipElement,
};

/// Composite components for common UI patterns.
///
/// See the [`composites`] module for full documentation.
pub use composites::{
    AnimatedContent, AnimatedContentElement, AnimatedSize, AnimatedSizeElement, AxisExtents,
    AxisGeometryError, AxisPosition, AxisRange, Button, ButtonAxisSizing, ButtonElement,
    ButtonShape, ButtonStyle, CellRange, Checkbox, CheckboxWithLabel, ContextMenu,
    ContextMenuElement, Disclosure, GridPosition, Label, LabelElement, LazyVStack,
    LazyVStackElement, Link, List, ListRow, MenuColors, MenuIcon, MenuItem, MenuItemKind,
    MenuItemStyle, MenuSizing, MenuStyle, MenuTrigger, MenuView, MenuViewElement, ProgressBar,
    RadioButton, RadioGroup, ReactiveText, RepaintBoundary, ScrollDirection, ScrollOffset,
    ScrollView, ScrollViewElement, ScrollWheelBehavior, ScrollbarVisibility, SearchField,
    SegmentedGroup, SelectableLabel, SizeAxes, Slider, Spinner, Stepper, Switch, SwitchElement,
    SwitchStyle, SwitchWithLabel, TableIndex, Toggle, ToggleElement, ToggleStyle, VirtualGrid,
    format_shortcut,
};

pub use component::Memo;
/// Transactional fine-grained reactive scopes and data-driven views.
pub use component::data::{
    Identifiable, LifecycleScope, Reactive, ReactiveElement, ReactiveScope, if_then,
};
pub use component::layout::{Grid, GridArea, Track};

/// Interaction state management.
///
/// See the [`interaction`] module for full documentation.
pub use interaction::{ElementId, InteractionState};

/// Lifecycle management for async-backed components.
///
/// See the [`lifecycle`] module for full documentation.
pub use lifecycle::{
    CancellableTask, CancellationToken, LifecycleContext, MountContext, RuntimeContext,
    SpawnOnDrop, TaskGroup, TaskHandle, TaskOutcome, TaskReport, TaskShutdownReport,
};

/// Performance metrics and instrumentation.
///
/// See the [`mod@metrics`] module for full documentation.
pub use metrics::{
    FrameLatencyHistogram, FrameMetrics, MetricsCollector, PresentSubmissionInterval,
    PresentSubmissionMetrics, collect_metrics, collect_present_submission_metrics, metrics,
    reset_metrics,
};

#[cfg(test)]
mod component_author_tests {
    use super::component_author::{
        BuildContext, ElementId, EventOutcome, InputEvent, LayoutContext, Rect,
    };

    #[test]
    fn component_author_surface_exports_core_authoring_types() {
        let _ = EventOutcome::ignored();
        let _ = Rect::from_xywh(0.0, 0.0, 1.0, 1.0);
        let _ = ElementId::new();
        let _: Option<InputEvent> = None;
        let _: usize = std::mem::size_of::<Option<BuildContext<'static>>>();
        let _: usize = std::mem::size_of::<Option<LayoutContext<'static>>>();
    }
}
