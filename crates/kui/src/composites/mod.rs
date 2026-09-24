//! Composite components for common UI patterns.
//!
//! This module provides ready-to-use components that combine primitives
//! and behaviors into useful widgets:
//!
//! - [`Button`] - Clickable button with label and styling
//! - [`ScrollView`] - Scrollable container with optional scrollbars
//! - [`LazyVStack`] - Virtualized vertical list for large datasets
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::{Button, ScrollView, LazyVStack};
//!
//! // Simple button
//! Button::text("Click Me")
//!     .primary()
//!     .on_click(|| println!("Clicked!"))
//!
//! // Scrollable content
//! ScrollView::vertical(VStack::new((
//!     TextView::new("Line 1"),
//!     TextView::new("Line 2"),
//! )))
//!
//! // Large list with virtualization
//! let items = (0..10000).map(|i| format!("Item {}", i)).collect();
//! LazyVStack::new(items, 32.0, |item| TextView::new(item))
//! ```

mod animated_builder;
mod animated_content;
mod animated_size;
mod binding_overlays;
mod button;
mod checkbox;
mod context_menu;
mod disclosure;
mod dynamic_shader_effect;
mod frosted_surface;
mod lazy_vstack;
mod link;
mod list;
pub mod menu;
mod progress;
mod pulse_opacity;
mod radio;
pub mod reactive_text;
mod repaint_boundary;
mod scroll_physics;
mod scroll_view;
mod search_field;
mod segmented_group;
mod selectable_label;
mod slider;
mod stable_text_slot;
mod switch;
mod tween_animation_builder;
pub mod virtual_grid;

pub use animated_builder::{AnimatedBuilder, AnimatedBuilderElement};
pub use animated_content::{AnimatedContent, AnimatedContentElement};
pub use animated_size::{AnimatedSize, AnimatedSizeElement, SizeAxes};
pub use binding_overlays::{
    AlertAction, alert_modal, confirmation_dialog_modal, popover, sheet_modal,
};
pub use button::{
    Button, ButtonAxisSizing, ButtonElement, ButtonShape, ButtonStyle, Label, LabelElement,
};
pub use dynamic_shader_effect::{
    AnimationHandle, DynamicShaderEffect, DynamicShaderEffectElement, ShaderEffectRegistrar,
    UniformContext, UniformsFn,
};
pub use frosted_surface::{FrostedSurface, FrostedSurfaceElement, frosted_surface};
pub use tween_animation_builder::{TweenAnimationBuilder, TweenAnimationBuilderElement};
// Re-export framework `ControlSize` for the common pattern of importing
// it alongside `Button` (mirrors how `ButtonControlSize` used to live
// in this module). The canonical location is `kui::ControlSize`.
pub use crate::environment::ControlSize;
pub use checkbox::{Checkbox, CheckboxElement, CheckboxStyle, CheckboxWithLabel};
pub use context_menu::{ContextMenu, ContextMenuElement, MenuTrigger};
pub use disclosure::{Disclosure, DisclosureStyle, Indicator};
pub use lazy_vstack::{LazyVStack, LazyVStackElement};
pub use link::{Link, LinkElement};
pub use list::{List, ListElement, ListRow, ListRowElement, text_list};
pub use menu::{
    MenuColors, MenuIcon, MenuItem, MenuItemKind, MenuItemStyle, MenuSizing, MenuStyle, MenuView,
    MenuViewElement, MenuWidth, format_shortcut,
};
pub use progress::{
    ProgressBar, ProgressBarElement, ProgressBarStyle, Spinner, SpinnerElement, SpinnerStyle,
};
pub use pulse_opacity::{PulseOpacity, PulseOpacityElement};
pub use radio::{RadioButton, RadioButtonElement, RadioButtonStyle, RadioGroup, RadioGroupElement};
pub use reactive_text::{ReactiveText, reactive_text};
pub use repaint_boundary::{RepaintBoundary, RepaintBoundaryElement};
pub use scroll_physics::ScrollPhysics;
pub use scroll_view::{
    ScrollDirection, ScrollOffset, ScrollView, ScrollViewElement, ScrollWheelBehavior,
    ScrollbarStyle, ScrollbarVisibility,
};
pub use search_field::SearchField;
pub use segmented_group::SegmentedGroup;
pub use selectable_label::{SelectableLabel, SelectableLabelElement};
pub use slider::{
    Slider, SliderElement, SliderOrientation, SliderRange, SliderStyle, Stepper, StepperElement,
    StepperStyle, VerticalSlider,
};
pub use stable_text_slot::{StableTextSlot, stable_text_slot};
pub use switch::{
    Switch, SwitchElement, SwitchStyle, SwitchWithLabel, Toggle, ToggleElement, ToggleStyle,
};
pub use virtual_grid::{
    AxisExtentBlock, AxisExtentProvider, AxisExtentSnapshot, AxisExtents, AxisGeometryError,
    AxisMeasurement, AxisMetricUpdate, AxisPosition, AxisRange, AxisWindow, AxisWindowPrediction,
    AxisWindowRequest, CellBuilder, CellRange, CellVicinity, GridCell, GridCellIdentity,
    GridChangeSet, GridContentUpdate, GridIdentityError, GridIdentityKey, GridPosition,
    GridViewportState, GridWindow, GridWindowPrediction, PreparedAxisViewport,
    PreparedGridAxisAdoption, PreparedGridViewport, RealizationBudget, RevealAlignment,
    RowMeasurementOwnership, TableIndex, VirtualGrid, VirtualGridElement, calculate_axis_window,
    calculate_grid_window,
};
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
pub use virtual_grid::{GridDiagnosticsSnapshot, RealizedGridCellSnapshot};
