//! Radio button + radio group composites.
//!
//! - [`RadioButton`]: a single round, focusable, keyboard-activatable selector
//!   tied to a shared [`Binding<T>`] and a `value: T`. Selected when
//!   `binding.get() == value`. Click or Space sets the binding to `value`.
//! - [`RadioGroup`]: a thin wrapper that stamps
//!   [`AccessibilityRole::RadioGroup`] on a vertically-stacked tuple of
//!   children. Composes any view (typically `RadioButton`s plus their labels)
//!   so callers can inline custom layouts inside the group.
//!
//! # Keyboard
//!
//! - **Space** (when a radio is focused) selects the radio.
//! - **Tab/Shift-Tab** moves focus across radios just like other focusables.
//! - **Arrow-key intra-group navigation** is on the Phase 4 roadmap (alongside
//!   focus restoration policy). Until then, Tab navigation suffices and the
//!   accessibility role still announces the group correctly to AT.
//!
//! # Why a separate composite from [`Checkbox`]
//!
//! Checkbox toggles a `bool`. Radio is one-of-N: each instance owns a `value`
//! and the binding is `Binding<T>`, not `Binding<bool>`. The visual treatment
//! (round vs. square, dot vs. checkmark) and accessibility role both differ.

use std::sync::Arc;

use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
};
use crate::component::ElementNode;
use crate::component::interactive::InteractionBindings;
use crate::component::{
    Accessible, BuildContext, CommandContext, CommandProvider, DirtyFlags, Element, EventContext,
    EventHandler, EventOutcome, Focusable, InputEvent, Lifecycle, VStack, VStackElement, View,
    ViewTuple,
};
use crate::gesture::PointerId;
use crate::input::{Command, CursorStyle, Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{
    ElementId, FocusBehavior, PointerSession, SessionCtx, SessionEndReason, SessionHandler,
};
use crate::layout::{BoxConstraints, Flexibility, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::state::Binding;
use crate::style::{Color, Shadow, Stroke};

/// Type alias keeping the on-select callback signature out of the
/// element/view structs so clippy::type-complexity stays quiet.
type OnSelectFn<T> = Arc<dyn Fn(&T) + Send + Sync>;

// ---------------------------------------------------------------------------
// RadioButtonStyle
// ---------------------------------------------------------------------------

/// Per-state styling for [`RadioButton`].
#[derive(Debug, Clone, PartialEq)]
pub struct RadioButtonStyle {
    /// Outer circle dimensions (square).
    pub size: Size,
    /// Inner dot diameter when selected.
    pub dot_diameter: f32,
    /// Background color when unselected.
    pub background: Color,
    /// Background color when unselected + hovered.
    pub background_hovered: Color,
    /// Background color when disabled.
    pub background_disabled: Color,
    /// Background color when selected.
    pub background_selected: Color,
    /// Background color when selected + hovered.
    pub background_selected_hovered: Color,
    /// Border when unselected + idle.
    pub border: Stroke,
    /// Border when unselected + hovered.
    pub border_hovered: Stroke,
    /// Border when focused (visible focus only).
    pub border_focused: Stroke,
    /// Border when selected.
    pub border_selected: Stroke,
    /// Border when disabled.
    pub border_disabled: Stroke,
    /// Inner dot color.
    pub dot_color: Color,
    /// Idle / hovered shadow stack.
    pub shadows: Vec<Shadow>,
    /// Focus ring shadow rendered only when `focus_visible == true`.
    pub shadow_focused: Vec<Shadow>,
}

impl Default for RadioButtonStyle {
    fn default() -> Self {
        Self {
            size: Size::new(16.0, 16.0),
            dot_diameter: 7.0,
            background: Color::rgb(0x18, 0x18, 0x25),
            background_hovered: Color::rgb(0x1f, 0x1f, 0x2e),
            background_disabled: Color::rgb(0x11, 0x11, 0x1b),
            background_selected: Color::rgb(0x18, 0x18, 0x25),
            background_selected_hovered: Color::rgb(0x1f, 0x1f, 0x2e),
            border: Stroke::new(Color::rgb(0x6c, 0x70, 0x86), 1.0),
            border_hovered: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            border_focused: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            border_selected: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            border_disabled: Stroke::new(Color::rgb(0x45, 0x47, 0x5a), 1.0),
            dot_color: Color::rgb(0x89, 0xb4, 0xfa),
            shadows: Vec::new(),
            shadow_focused: vec![Shadow::ring(2.0, Color::rgba(0x89, 0xb4, 0xfa, 0x4d))],
        }
    }
}

// ---------------------------------------------------------------------------
// RadioButton
// ---------------------------------------------------------------------------

/// A single radio button bound to a shared [`Binding<T>`] and a fixed `value`.
///
/// The button reads the binding's current value: it's "selected" when the
/// binding equals `value`. Selecting writes `value` back into the binding,
/// which deselects siblings sharing the same binding.
pub struct RadioButton<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    selection: Binding<T>,
    value: T,
    style: RadioButtonStyle,
    disabled: bool,
    on_select: Option<OnSelectFn<T>>,
    accessibility_label: Option<String>,
}

impl<T> RadioButton<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// Create a radio bound to `selection`. Selected when `selection == value`.
    pub fn new(selection: Binding<T>, value: T) -> Self {
        Self {
            selection,
            value,
            style: RadioButtonStyle::default(),
            disabled: false,
            on_select: None,
            accessibility_label: None,
        }
    }

    /// Apply a custom style.
    #[must_use]
    pub fn style(mut self, style: RadioButtonStyle) -> Self {
        self.style = style;
        self
    }

    /// Disable the radio (no click, no keyboard, no focus).
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Add a callback fired with a borrow of the value when the radio is
    /// selected (mirrors `Checkbox::on_toggle`).
    #[must_use]
    pub fn on_select<F: Fn(&T) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_select = Some(Arc::new(f));
        self
    }

    /// Set an accessibility label.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

impl<T> View for RadioButton<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    type Element = RadioButtonElement<T>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let id = ElementId::new();
        let target = SubscriberTarget::for_element(id, ctx, crate::component::DirtyKind::Paint)
            .with_accessibility();
        let (_, selection_dependency) = DirectDependency::subscribe(&self.selection, target);
        let InteractionBindings {
            hovered: Some(hovered),
            pressed: Some(pressed),
            focused: Some(focused),
            focus_visible: Some(focus_visible),
            ..
        } = InteractionBindings::builder(ctx, id)
            .hovered()
            .pressed()
            .focused()
            .focus_visible()
            .build()
        else {
            unreachable!("requested slots are always populated by the builder")
        };
        RadioButtonElement {
            id,
            selection: self.selection.clone(),
            selection_dependency,
            value: self.value.clone(),
            style: self.style.clone(),
            disabled: self.disabled,
            on_select: self.on_select.clone(),
            accessibility_label: self.accessibility_label.clone(),
            hovered,
            pressed,
            focused,
            focus_visible,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Paint)
                .with_accessibility();
        let (_, dependency_update) = element
            .selection_dependency
            .prepare_read_or_replace(&self.selection, target);
        let changed = element.style != self.style
            || element.disabled != self.disabled
            || element.value != self.value
            || element.accessibility_label != self.accessibility_label;
        element.selection = self.selection.clone();
        element.value = self.value.clone();
        element.style = self.style.clone();
        element.disabled = self.disabled;
        element.on_select = self.on_select.clone();
        element.accessibility_label = self.accessibility_label.clone();
        element.dirty.clear_rebuild();
        dependency_update.commit(&mut element.selection_dependency);
        changed
    }
}

/// Element backing [`RadioButton`].
pub struct RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    id: ElementId,
    selection: Binding<T>,
    selection_dependency: DirectDependency,
    value: T,
    style: RadioButtonStyle,
    disabled: bool,
    on_select: Option<OnSelectFn<T>>,
    accessibility_label: Option<String>,
    hovered: Binding<bool>,
    pressed: Binding<bool>,
    focused: Binding<bool>,
    focus_visible: Binding<bool>,
    dirty: DirtyFlags,
}

impl<T> RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    /// True when the bound selection equals this radio's `value`.
    #[inline]
    #[must_use]
    pub fn is_selected(&self) -> bool {
        self.selection
            .try_get()
            .is_some_and(|current| current == self.value)
    }

    #[inline]
    #[must_use]
    pub fn is_hovered(&self) -> bool {
        self.hovered.try_get().unwrap_or(false)
    }

    #[inline]
    #[must_use]
    pub fn is_pressed(&self) -> bool {
        self.pressed.try_get().unwrap_or(false)
    }

    #[inline]
    #[must_use]
    pub fn is_focused(&self) -> bool {
        self.focused.try_get().unwrap_or(false)
    }

    #[inline]
    #[must_use]
    pub fn is_focus_visible(&self) -> bool {
        self.focus_visible.try_get().unwrap_or(false)
    }

    fn select(&mut self) {
        if self.is_selected() {
            return;
        }
        self.selection.set(self.value.clone());
        if let Some(cb) = &self.on_select {
            cb(&self.value);
        }
    }

    fn activate_from_keyboard(&mut self, event: &KeyboardEvent) -> EventOutcome {
        if !self.is_focused() || self.disabled {
            return EventOutcome::ignored();
        }
        let KeyboardEvent::Pressed {
            key,
            repeat,
            modifiers,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        if *repeat || !modifiers.is_empty() {
            return EventOutcome::ignored();
        }
        if matches!(key, Key::Named(NamedKey::Space)) {
            self.select();
            return EventOutcome::handled();
        }
        EventOutcome::ignored()
    }

    fn activate(&mut self) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        self.select();
        EventOutcome::handled()
    }

    /// Apply the release half of a press session: clear pressed, then
    /// select this radio when the cursor is still inside `bounds`.
    fn handle_press_release(&mut self, cursor: Point, bounds: Rect) {
        self.pressed.set(false);
        if self.disabled || !bounds.contains(cursor) {
            return;
        }
        self.select();
    }
}

/// Marker session handler for a radio press. Generic over the radio's
/// `value` type so `holder_mut` downcasts to the right concrete
/// element. State lives on [`RadioButtonElement`]; the handler resolves
/// it live and delegates to [`RadioButtonElement::handle_press_release`].
struct RadioPressHandler<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    _phantom: std::marker::PhantomData<fn() -> T>,
}

impl<T> Default for RadioPressHandler<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn default() -> Self {
        Self {
            _phantom: std::marker::PhantomData,
        }
    }
}

impl<T> SessionHandler for RadioPressHandler<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn on_move(&mut self, _ctx: &mut SessionCtx<'_>) {}

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, reason: SessionEndReason) {
        let cursor = ctx.cursor();
        if let Some((radio, bounds)) = ctx.holder_mut::<RadioButtonElement<T>>() {
            // Only an unclaimed pointer-up selects. Every other terminal
            // reason transfers/cancels ownership and only clears press state.
            if matches!(reason, SessionEndReason::PointerUp) {
                radio.handle_press_release(cursor, bounds);
            } else {
                radio.pressed.set(false);
            }
        }
    }
}

impl<T> Element for RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.style.size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let center = Point::new(size.width * 0.5, size.height * 0.5);
        let radius = size.width.min(size.height) * 0.5;

        let selected = self.is_selected();
        let hovered = self.is_hovered();
        let focus_visible = self.is_focus_visible();

        let bg = if self.disabled {
            self.style.background_disabled
        } else if selected && hovered {
            self.style.background_selected_hovered
        } else if selected {
            self.style.background_selected
        } else if hovered {
            self.style.background_hovered
        } else {
            self.style.background
        };
        let border = if self.disabled {
            self.style.border_disabled
        } else if focus_visible {
            self.style.border_focused
        } else if selected {
            self.style.border_selected
        } else if hovered {
            self.style.border_hovered
        } else {
            self.style.border
        };

        ctx.fill_circle(center, radius, bg);
        ctx.stroke_circle(center, radius - border.width * 0.5, border);
        if focus_visible && !self.disabled {
            for shadow in &self.style.shadow_focused {
                ctx.draw_shadow(
                    Rect::new(Point::ZERO, size),
                    crate::layout::CornerRadii::all(radius),
                    *shadow,
                );
            }
        }

        if selected {
            ctx.fill_circle(center, self.style.dot_diameter * 0.5, self.style.dot_color);
        }
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn cursor_style(&self) -> Option<CursorStyle> {
        Some(if self.disabled {
            CursorStyle::NotAllowed
        } else {
            CursorStyle::Pointer
        })
    }

    fn flexibility(&self) -> Flexibility {
        Flexibility::Fixed
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl<T> Lifecycle for RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.selection_dependency.detach();
    }
}

impl<T> EventHandler for RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseLeft { .. } => {
                self.hovered.set(false);
                self.pressed.set(false);
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused.set(false);
                self.focus_visible.set(false);
                EventOutcome::handled()
            }
            _ if self.disabled => EventOutcome::ignored(),
            InputEvent::PointerEntered { .. } => {
                self.hovered.set(true);
                EventOutcome::handled()
            }
            InputEvent::FocusGained { visible, .. } => {
                self.focused.set(true);
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::FocusVisibilityChanged { visible, .. } => {
                self.focus_visible.set(*visible);
                EventOutcome::handled()
            }
            InputEvent::Keyboard { event, .. } => self.activate_from_keyboard(event),
            InputEvent::MouseMoved { x, y, .. } => {
                let now_hovered = bounds.contains(Point::new(*x, *y));
                self.hovered.set(now_hovered);
                EventOutcome::ignored()
            }
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } => {
                if *button != MouseButton::Left || !*pressed {
                    return EventOutcome::ignored();
                }
                let point = Point::new(*x, *y);
                if !bounds.contains(point) {
                    return EventOutcome::ignored();
                }
                self.pressed.set(true);
                if !ctx.request_session(PointerSession::cooperative(
                    PointerId::mouse_button(MouseButton::Left),
                    self.id,
                    point,
                    Box::new(RadioPressHandler::<T>::default()),
                )) {
                    self.pressed.set(false);
                    return EventOutcome::ignored();
                }
                EventOutcome::capture_current(ctx)
            }
            _ => EventOutcome::ignored(),
        }
    }
}

impl<T> Focusable for RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }
}

impl<T> CommandProvider for RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn on_command(
        &mut self,
        command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if command.id() == Command::ACTIVATE_ID {
            self.activate()
        } else {
            EventOutcome::ignored()
        }
    }
}

impl<T> Accessible for RadioButtonElement<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let selected = self.is_selected();
        let mut node = AccessibilityNode::new(AccessibilityRole::Radio)
            .element_id(self.id)
            .state(AccessibilityState {
                focused: self.is_focused(),
                selected,
                toggled: Some(selected),
                expanded: None,
                multiselectable: false,
                disabled: self.disabled,
            });
        if !self.disabled {
            node = node
                .action(AccessibilityAction::Focus)
                .action(AccessibilityAction::Press);
        }
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        Some(node)
    }

    fn is_semantic_boundary(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// RadioGroup
// ---------------------------------------------------------------------------

/// Vertical container stamping [`AccessibilityRole::RadioGroup`] on children.
///
/// Pure structural wrapper — does not own the selection binding, because
/// callers typically interleave radios with their labels and other markup.
/// See module docs for the keyboard story.
pub struct RadioGroup<C: ViewTuple> {
    children: VStack<C>,
    accessibility_label: Option<String>,
}

impl<C: ViewTuple> RadioGroup<C> {
    /// Create a radio group around `children`.
    pub fn new(children: C) -> Self {
        Self {
            children: VStack::new(children).spacing(8.0),
            accessibility_label: None,
        }
    }

    /// Set vertical spacing between radios.
    #[must_use]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.children = self.children.spacing(spacing);
        self
    }

    /// Set an accessibility label on the group container.
    #[must_use]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

impl<C: ViewTuple> View for RadioGroup<C> {
    type Element = RadioGroupElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        RadioGroupElement {
            id: ElementId::new(),
            inner: self.children.build(ctx),
            accessibility_label: self.accessibility_label.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let label_changed = element.accessibility_label != self.accessibility_label;
        element.accessibility_label = self.accessibility_label.clone();
        // VStack's rebuild is the source of truth for child reconciliation.
        let children_changed = self.children.rebuild(&mut element.inner, ctx);
        element.dirty.clear_rebuild();
        label_changed | children_changed
    }
}

/// Element backing [`RadioGroup`].
pub struct RadioGroupElement {
    id: ElementId,
    inner: VStackElement,
    accessibility_label: Option<String>,
    dirty: DirtyFlags,
}

impl RadioGroupElement {
    /// Borrow the inner VStack element (useful for tests).
    #[inline]
    pub fn inner(&self) -> &VStackElement {
        &self.inner
    }
}

impl Element for RadioGroupElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent forwarder: the inner VStack measures + positions its own
        // children into its `cached_child_bounds` in this single pass.
        Element::layout(&mut self.inner, constraints, ctx)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        Element::render(&self.inner, ctx, size);
    }

    // Deliberately no EventHandler: the unified host hit-tests and dispatches
    // to the radio child itself. Parent-side forwarding would reuse the
    // group's authenticated event/session provenance for a different holder.

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        Element::children(&self.inner)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        Element::children_mut(&mut self.inner)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        Element::cached_child_bounds(&self.inner)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Accessible for RadioGroupElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let mut node = AccessibilityNode::new(AccessibilityRole::RadioGroup).element_id(self.id);
        if let Some(label) = &self.accessibility_label {
            node = node.name(label.clone());
        }
        Some(node)
    }
}

// Suppress an unused-import warning for Reconciler that surfaces only when the
// crate's strict-warning lint policy fires; Reconciler is exposed through the
// trait surface used by VStack's rebuild.
#[allow(dead_code)]
fn _reconciler_marker(_r: Reconciler) {}

#[cfg(test)]
mod tests;
