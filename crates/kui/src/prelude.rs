//! The app-author prelude: `use kui::prelude::*;` covers the golden path.
//!
//! One import brings the application-authoring vocabulary into scope —
//! containers (`VStack`/`HStack`/`ZStack`/`Grid`), primitives (`TextView`,
//! shapes, images), the composite control set (`Button`, `TextField`,
//! `ScrollView`, `VirtualGrid`, ...), data-driven views (`If`, `ForEach`,
//! [`Reactive::scope`](crate::component::data::Reactive::scope)), state types
//! (`Signal`/`Binding`/`Observable`), `ReactiveContext`, styling/theming, and
//! the modifier traits whose methods
//! hang off every [`View`](crate::View).
//!
//! Element/addon authors (custom `Element` impls, reconciler integration)
//! should reach for [`element_prelude`](crate::element_prelude) instead,
//! which carries the retained-side machinery (`AnyElement`, `Reconciler`,
//! `DirtyFlags`, event plumbing).
//!
//! The `tests` module at the bottom is a compile gate: every golden-path
//! symbol is asserted importable, so the prelude cannot silently drift
//! from the app-authoring surface again (audit C-026).

pub use crate::App;
pub use crate::animation::{
    AnimationChannel, AnimationPolicy, AnimationSpec, AnimationSpecError, AnimationStep, Curve,
    Keyframe, KeyframeInterpolation, Keyframes, Spring, Transaction, with_animation,
    with_transaction,
};
pub use crate::component::primitives::{Empty, GraphicView, ImageView, RectView, SymbolView};
pub use crate::component::{
    AnimationModifiers, AnyElement, AnyView, BuildContext, DirtyFlags, Element, EventCapture,
    EventContext, EventDisposition, EventFocus, EventInvalidation, EventOutcome, EventPhase,
    EventTimestamp, FocusReason, InputEvent, InteractionModifiers, LayoutContext, LayoutModifiers,
    RetainedRemovals, SceneScope, SceneSwitch, View, ViewExt, ViewTuple, VisualModifiers,
};
pub use crate::environment::{Environment, KuiControlTheme};
pub use crate::graphic::{GraphicDocument, GraphicFit, GraphicIntent, GraphicQuality};
pub use crate::image::{ImageDocument, ImageFit, ImageSampling};
pub use crate::input::{CursorStyle, MouseButton};
pub use crate::interaction::{ElementId, FocusBehavior, FocusRestorePolicy};
pub use crate::layout::{
    Align, Align2, AlignContent, AlignItems, Axis, Breakpoint, CornerRadii, EdgeInsets,
    FlexDirection, FlexItemStyle, FlexWrap, Flexibility, JustifyContent, Length, Point, Rect,
    ResponsiveValue, Size, SizeConstraint, Transform2D,
};
pub use crate::lifecycle::MountContext;
pub use crate::reconciler::Reconciler;
pub use crate::render::{BoxStyle, RenderContext};
pub use crate::responsive::{
    ContainerMetrics, Responsive, ResponsiveCondition, ResponsiveFrameSpec, StyleContext,
    ViewportMetrics,
};
pub use crate::scene::SceneId;
pub use crate::style::{Color, Stroke};
pub use crate::window::{
    LatencyProfile, WindowController, WindowError, WindowHandle, WindowInstancePolicy, WindowKind,
    WindowLogicalSize, WindowMonitorIdentity, WindowOpenRequest, WindowOptions,
    WindowPhysicalPosition, WindowPhysicalSize, WindowPlacement, WindowPosition,
    WindowPresentation, WindowSessionContext, WindowSessionId, WindowSessionListSnapshot,
    WindowSessionSnapshot,
};

// --- App-authoring surface (audit C-026) -----------------------------

pub use crate::component::data::{
    DynForEach, DynView, Identifiable, LifecycleScope, Reactive, ReactiveScope, StaticSceneScope,
    TabBar, TabContainer, TabStrip, for_each_identified,
};
pub use crate::component::layout::{Grid, GridArea, Track};
pub use crate::component::primitives::{
    CanvasView, CircleView, LineView, SvgView, TruncatingText, truncating_text_with_tooltip,
};
pub use crate::component::{
    Flex, FlexItem, ForEach, Frame, HStack, If, Memo, Padding, Spacer, TextField,
    TextFieldEscapeBehavior, TextFieldStyle, TextView, ThemeProvider, VStack, ViewThatFits, ZStack,
    if_then,
};
pub use crate::composites::{
    AnimatedContent, AnimatedSize, AxisExtents, AxisGeometryError, AxisPosition, AxisRange, Button,
    ButtonStyle, CellRange, Checkbox, CheckboxWithLabel, ContextMenu, ControlSize, Disclosure,
    GridPosition, Label, Link, List, ListRow, MenuItem, MenuItemKind, MenuTrigger, MenuView,
    ProgressBar, RadioButton, RadioGroup, ReactiveText, RepaintBoundary, ScrollDirection,
    ScrollOffset, ScrollView, ScrollbarVisibility, SearchField, SegmentedGroup, SelectableLabel,
    Slider, Spinner, Stepper, Switch, SwitchWithLabel, TableIndex, Toggle, VirtualGrid,
};
pub use crate::environment::{SystemColorScheme, ThemeController, ThemeMode, ThemeSelection};
pub use crate::reactive::{ReactiveContext, ReactiveValue};
pub use crate::state::{Binding, FocusState, Observable, Signal, StateRef};
pub use crate::style::{FontFamily, TextStyle, font_family};

#[cfg(test)]
mod tests {
    //! Audit C-026 compile gate: `use kui::prelude::*` must cover the
    //! app-author golden path — containers, primitives, composites,
    //! data views (including `Reactive::scope`), state types,
    //! `ReactiveContext`, and the modifier traits. Every name
    //! below is part of the canonical app-authoring surface; removing
    //! one from the prelude breaks this build, which is the point.
    #![allow(unused_imports)]

    use crate::prelude::{
        // Composites (controls)
        AnimatedContent,
        AnimationChannel,
        // Modifier traits (fluent methods on View)
        AnimationModifiers,
        AnimationPolicy,
        AnimationSpec,
        AnimationSpecError,
        AnimationStep,
        // App + windows (pre-existing surface)
        App,
        // State & reactivity
        Binding,
        Button,
        ButtonStyle,
        // Primitives
        CanvasView,
        Checkbox,
        CircleView,
        // Styling & theming
        Color,
        ContextMenu,
        Curve,
        Disclosure,
        // Data-driven views & scopes
        DynView,
        Empty,
        // Containers & layout views
        Flex,
        FlexItem,
        FocusState,
        FontFamily,
        ForEach,
        Frame,
        Grid,
        GridArea,
        HStack,
        If,
        ImageView,
        InteractionModifiers,
        Keyframe,
        KeyframeInterpolation,
        Keyframes,
        Label,
        LayoutModifiers,
        LifecycleScope,
        LineView,
        Link,
        List,
        ListRow,
        Memo,
        MenuItem,
        MenuView,
        Observable,
        Padding,
        ProgressBar,
        RadioButton,
        RadioGroup,
        Reactive,
        ReactiveContext,
        ReactiveScope,
        ReactiveText,
        RectView,
        RepaintBoundary,
        SceneScope,
        SceneSwitch,
        ScrollDirection,
        ScrollView,
        ScrollbarVisibility,
        SearchField,
        SegmentedGroup,
        SelectableLabel,
        Signal,
        Slider,
        Spacer,
        Spinner,
        Spring,
        StateRef,
        Stepper,
        Stroke,
        SvgView,
        Switch,
        SwitchWithLabel,
        SymbolView,
        TabBar,
        TabContainer,
        TextField,
        TextFieldStyle,
        TextStyle,
        TextView,
        ThemeController,
        ThemeMode,
        ThemeProvider,
        ThemeSelection,
        Toggle,
        Track,
        Transaction,
        TruncatingText,
        VStack,
        View,
        ViewExt,
        ViewThatFits,
        VirtualGrid,
        VisualModifiers,
        WindowHandle,
        WindowOptions,
        ZStack,
        font_family,
        for_each_identified,
        if_then,
        with_animation,
        with_transaction,
    };

    #[test]
    fn prelude_covers_the_app_golden_path() {
        // The `use` block above is the assertion — it fails to compile
        // if any golden-path symbol leaves the prelude.
    }
}
