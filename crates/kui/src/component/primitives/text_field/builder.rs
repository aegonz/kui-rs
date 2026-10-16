//! Public `TextField` view builder and its `View` impl.

use std::sync::Arc;

use crate::accessibility::AccessibilityRole;
use crate::component::context::BuildContext;
use crate::component::dirty::DirtyFlags;
use crate::component::traits::View;
use crate::environment::KuiControlTheme;
use crate::interaction::ElementId;
use crate::layout::{Align2, EdgeInsets, Size};
use crate::reactive::dependency::{DirectDependency, SubscriberTarget};
use crate::state::{Binding, FocusState};
use crate::style::TextStyle;

use super::InputFilter;
use super::TextFieldElement;
use super::style::{OnChangeCallback, TextFieldEscapeBehavior, TextFieldStyle};
use super::support::{create_hover_binding, grapheme_count};

/// A single-line editable text field.
pub struct TextField {
    pub(super) value: Binding<String>,
    pub(super) placeholder: String,
    pub(super) secure: bool,
    pub(super) disabled: bool,
    pub(super) restore_focus_when_enabled: bool,
    pub(super) error: bool,
    pub(super) escape_behavior: TextFieldEscapeBehavior,
    pub(super) select_all_on_focus: bool,
    pub(super) hit_test_margin: EdgeInsets,
    pub(super) focused: Option<FocusState>,
    pub(super) style: TextFieldStyle,
    pub(super) accessibility_role: Option<AccessibilityRole>,
    pub(super) on_submit: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) on_cancel: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) on_blur: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) on_change: Option<OnChangeCallback>,
    pub(super) submit_blurs: bool,
    pub(super) input_filter: InputFilter,
    pub(super) max_length: Option<usize>,
    pub(super) on_nav_prev: Option<Arc<dyn Fn() + Send + Sync>>,
    pub(super) on_nav_next: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl TextField {
    /// Create a text field bound to a string value.
    pub fn new(value: Binding<String>) -> Self {
        Self {
            value,
            placeholder: String::new(),
            secure: false,
            disabled: false,
            restore_focus_when_enabled: false,
            error: false,
            escape_behavior: TextFieldEscapeBehavior::Ignore,
            select_all_on_focus: false,
            hit_test_margin: EdgeInsets::ZERO,
            focused: None,
            style: TextFieldStyle::default(),
            accessibility_role: None,
            on_submit: None,
            on_cancel: None,
            on_blur: None,
            on_change: None,
            submit_blurs: false,
            input_filter: InputFilter::Unrestricted,
            max_length: None,
            on_nav_prev: None,
            on_nav_next: None,
        }
    }

    /// Override the semantic accessibility role exposed by this field.
    ///
    /// Defaults to [`AccessibilityRole::TextField`] (or
    /// [`AccessibilityRole::PasswordField`] when `secure` is enabled). Useful
    /// for composites such as [`crate::composites::SearchField`] that wrap
    /// `TextField` but want platform AT to announce a different role.
    #[must_use]
    pub fn accessibility_role(mut self, role: AccessibilityRole) -> Self {
        self.accessibility_role = Some(role);
        self
    }

    /// Set placeholder text shown while the bound value is empty.
    #[must_use]
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Enable secure display mode.
    #[must_use]
    pub fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self
    }

    /// Disable the text field.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Restore focus when this field becomes enabled again after temporarily
    /// losing focus because it was disabled.
    ///
    /// Focus is still cleared while the field is disabled; this only restores
    /// the same field after it becomes focusable again.
    #[must_use]
    pub fn restore_focus_when_enabled(mut self, restore: bool) -> Self {
        self.restore_focus_when_enabled = restore;
        self
    }

    /// Mark the text field as having an input error.
    #[must_use]
    pub fn error(mut self, error: bool) -> Self {
        self.error = error;
        self
    }

    /// Set how this text field handles an unmodified Escape key press.
    #[must_use]
    pub fn escape_behavior(mut self, behavior: TextFieldEscapeBehavior) -> Self {
        self.escape_behavior = behavior;
        self
    }

    /// Clear non-empty text on Escape; when already empty, clear keyboard focus.
    #[must_use]
    pub fn clear_or_blur_on_escape(self) -> Self {
        self.escape_behavior(TextFieldEscapeBehavior::ClearOrBlur)
    }

    /// Select the entire current value when the field receives focus.
    #[must_use]
    pub fn select_all_on_focus(mut self, select: bool) -> Self {
        self.select_all_on_focus = select;
        self
    }

    /// Expand this field's pointer hit target without changing layout.
    ///
    /// Accepts per-side margins via [`EdgeInsets`]. For uniform expansion
    /// on all four sides, pass `EdgeInsets::all(value)`. Negative
    /// components are clamped to zero.
    ///
    /// See ADR-017 for the migration from a scalar `f32` to per-side
    /// margins.
    #[must_use]
    pub fn hit_test_margin(mut self, margin: EdgeInsets) -> Self {
        self.hit_test_margin = EdgeInsets {
            top: margin.top.max(0.0),
            right: margin.right.max(0.0),
            bottom: margin.bottom.max(0.0),
            left: margin.left.max(0.0),
        };
        self
    }

    /// Bind this field's focus state to caller-owned reactive state.
    ///
    /// The provided [`FocusState`] reflects framework focus changes (so a
    /// reactive scope that reads it rebuilds on focus transitions) and lets the caller
    /// drive focus via [`FocusState::request_focus`] /
    /// [`FocusState::request_blur`]. Unlike a `Binding<bool>`, framework
    /// writes to the focus state only invalidate views that observed the
    /// state — not the scope that created it.
    #[must_use]
    pub fn focus_state(mut self, focused: FocusState) -> Self {
        self.focused = Some(focused);
        self
    }

    /// Set visual style.
    ///
    /// Fields the caller leaves at `TextFieldStyle::default()` baseline
    /// inherit from the active `KuiControlTheme`. Only fields the caller
    /// explicitly changes from baseline win over the theme.
    #[must_use]
    pub fn style(mut self, style: TextFieldStyle) -> Self {
        self.style = style;
        self
    }

    /// Set the callback fired when Enter is pressed while focused.
    #[must_use]
    pub fn on_submit<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_submit = Some(Arc::new(f));
        self
    }

    /// When set, pressing Enter releases keyboard focus after firing
    /// [`on_submit`](Self::on_submit). Defaults to `false` so existing
    /// callers (e.g. multi-line-ish workflows that submit but stay
    /// focused) keep their current behaviour.
    #[must_use]
    pub fn submit_blurs(mut self, blurs: bool) -> Self {
        self.submit_blurs = blurs;
        self
    }

    /// Set the callback fired for an unmodified Escape key press while focused.
    #[must_use]
    pub fn on_cancel<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_cancel = Some(Arc::new(f));
        self
    }

    /// Set the callback fired when this field loses focus.
    #[must_use]
    pub fn on_blur<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_blur = Some(Arc::new(f));
        self
    }

    /// Set the callback fired when the bound value changes due to user input
    /// (keystroke, IME commit, escape-clear, backspace, delete, etc.).
    ///
    /// The callback receives the new value after the binding has been
    /// updated. It does **not** fire when the underlying `Binding<String>` is
    /// mutated programmatically from outside the field (e.g. by a sibling
    /// view setting the binding directly); those writes are already
    /// event-driven, and the caller knows what they did.
    ///
    /// Mirrors Flutter's `TextField.onChanged`.
    #[must_use]
    pub fn on_change<F>(mut self, f: F) -> Self
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        self.on_change = Some(Arc::new(f));
        self
    }

    /// Restrict which content this field accepts on input.
    ///
    /// The filter is evaluated against the prospective value on every
    /// insert (keystroke, pasted run, IME commit), so multi-character
    /// constraints hold — e.g. [`InputFilter::Decimal`] permits at most
    /// one decimal point. Rejected edits leave the value, caret, and
    /// selection untouched. Defaults to [`InputFilter::Unrestricted`].
    #[must_use]
    pub fn input_filter(mut self, filter: InputFilter) -> Self {
        self.input_filter = filter;
        self
    }

    /// Convenience for
    /// [`input_filter(InputFilter::Decimal)`](Self::input_filter): accept
    /// only non-negative decimal numbers (digits and at most one `.`).
    #[must_use]
    pub fn numeric(self) -> Self {
        self.input_filter(InputFilter::Decimal)
    }

    /// Reject any edit whose resulting value would exceed `max` graphemes.
    ///
    /// Evaluated against the whole prospective value on every insert
    /// (keystroke, paste, IME commit), exactly like [`input_filter`](Self::input_filter):
    /// a rejected edit leaves the value, caret, and selection untouched.
    /// `None` (the default) imposes no limit.
    #[must_use]
    pub fn max_length(mut self, max: usize) -> Self {
        self.max_length = Some(max);
        self
    }

    /// Fired when the caret is at the field's start and the user presses
    /// Left-Arrow or Backspace. Lets a segmented composite hop focus to the
    /// previous field. When unset, the keys behave as today (no-op at the
    /// boundary). The callback runs *instead of* the boundary key's default.
    #[must_use]
    pub fn on_nav_prev<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_nav_prev = Some(Arc::new(f));
        self
    }

    /// Fired when the caret is at the field's end, there is no active
    /// selection, and the user presses Right-Arrow without Shift. Lets a
    /// segmented composite hop focus to the next field. When unset, the
    /// key behaves as today (no-op at the boundary). The callback runs
    /// *instead of* the boundary key's default.
    #[must_use]
    pub fn on_nav_next<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_nav_next = Some(Arc::new(f));
        self
    }
}

impl View for TextField {
    type Element = TextFieldElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        // Resolve user/theme code before allocating state, installing exact
        // edges, or publishing focus-owner metadata. A theme panic must leave
        // no externally visible half-built field.
        let resolved_style = self.resolve_style(ctx.control_theme(), &ctx.style_context());
        let element_id = ElementId::new();
        let focused = self.focused.clone().unwrap_or_default();
        let value_target =
            SubscriberTarget::for_element(element_id, ctx, crate::component::DirtyKind::Rebuild)
                .with_accessibility();
        let (current_value, value_dependency) =
            DirectDependency::subscribe(&self.value, value_target);
        let focus_target =
            SubscriberTarget::for_element(element_id, ctx, crate::component::DirtyKind::Rebuild)
                .with_accessibility();
        let (_, focus_dependency) = DirectDependency::subscribe(&focused, focus_target);
        let hovered = create_hover_binding(ctx, element_id);
        let current_value = current_value.unwrap_or_default();
        let caret_index = grapheme_count(&current_value);
        let element = TextFieldElement {
            id: element_id,
            // The build subscribes and reads the value, so the field is born
            // with nothing left for a first visit to do.
            dirty: DirtyFlags::new(),
            value: self.value.clone(),
            value_dependency,
            placeholder: self.placeholder.clone(),
            secure: self.secure,
            disabled: self.disabled,
            restore_focus_when_enabled: self.restore_focus_when_enabled,
            error: self.error,
            escape_behavior: self.escape_behavior,
            select_all_on_focus: self.select_all_on_focus,
            hit_test_margin: self.hit_test_margin,
            focused,
            focus_dependency,
            hovered,
            style: resolved_style,
            text_style: TextStyle::default().align(Align2::LEFT_CENTER),
            text_size: Size::ZERO,
            last_value: current_value,
            caret_index,
            selection_anchor: None,
            selecting_with_pointer: false,
            pointer_selection_local_x: 0.0,
            pointer_selection_last_tick: None,
            ime_preedit: String::new(),
            ime_cursor: None,
            caret_offsets: vec![0.0],
            horizontal_scroll: 0.0,
            reveal_secure: false,
            blink_epoch: ctx.animation_time(),
            blink_state: None,
            pointer_selection_ticker: None,
            accessibility_role: self.accessibility_role,
            on_submit: self.on_submit.clone(),
            on_cancel: self.on_cancel.clone(),
            on_blur: self.on_blur.clone(),
            on_change: self.on_change.clone(),
            submit_blurs: self.submit_blurs,
            input_filter: self.input_filter,
            max_length: self.max_length,
            on_nav_prev: self.on_nav_prev.clone(),
            on_nav_next: self.on_nav_next.clone(),
            clipboard: ctx.services().and_then(|s| s.clipboard().cloned()),
        };
        // This is the build commit point: all fallible input resolution,
        // subscription, state allocation, and field cloning succeeded. Owner
        // metadata is non-reactive, so publication cannot enqueue a frame.
        element.focused.set_bound_element_id(element_id);
        element
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let value_target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Rebuild)
                .with_accessibility();
        let (current_value, value_dependency_update) = element
            .value_dependency
            .prepare_read_or_replace(&self.value, value_target);
        let current_value = current_value.unwrap_or_default();
        let resolved_style = self.resolve_style(ctx.control_theme(), &ctx.style_context());
        let value_changed = element.last_value != current_value;
        let focused = self
            .focused
            .clone()
            .unwrap_or_else(|| element.focused.clone());
        let focused_changed = !element.focused.shares_state(&focused);
        let focus_target =
            SubscriberTarget::for_element(element.id, ctx, crate::component::DirtyKind::Rebuild)
                .with_accessibility();
        let (_, focus_dependency_update) = element
            .focus_dependency
            .prepare_read_or_replace(&focused, focus_target);
        let changed = value_changed
            || element.value != self.value
            || element.placeholder != self.placeholder
            || element.secure != self.secure
            || element.disabled != self.disabled
            || element.restore_focus_when_enabled != self.restore_focus_when_enabled
            || element.error != self.error
            || element.escape_behavior != self.escape_behavior
            || element.select_all_on_focus != self.select_all_on_focus
            || element.hit_test_margin != self.hit_test_margin
            || focused_changed
            || element.style != resolved_style
            || element.accessibility_role != self.accessibility_role
            || element.submit_blurs != self.submit_blurs
            || element.input_filter != self.input_filter
            || element.max_length != self.max_length;

        element.value = self.value.clone();
        element.placeholder = self.placeholder.clone();
        if !self.secure {
            // Don't carry a stale reveal flag if the field is no longer secure.
            element.reveal_secure = false;
        }
        element.secure = self.secure;
        element.disabled = self.disabled;
        element.restore_focus_when_enabled = self.restore_focus_when_enabled;
        element.error = self.error;
        element.escape_behavior = self.escape_behavior;
        element.select_all_on_focus = self.select_all_on_focus;
        element.hit_test_margin = self.hit_test_margin;
        element.style = resolved_style;
        element.accessibility_role = self.accessibility_role;
        element.on_submit = self.on_submit.clone();
        element.on_cancel = self.on_cancel.clone();
        element.on_blur = self.on_blur.clone();
        element.on_change = self.on_change.clone();
        element.submit_blurs = self.submit_blurs;
        element.input_filter = self.input_filter;
        element.max_length = self.max_length;
        element.on_nav_prev = self.on_nav_prev.clone();
        element.on_nav_next = self.on_nav_next.clone();
        element.clipboard = ctx.services().and_then(|s| s.clipboard().cloned());
        element.last_value = current_value;
        element.clamp_caret_to_value();
        element.clamp_selection_to_value();
        element.dirty.clear_rebuild();

        value_dependency_update.commit(&mut element.value_dependency);
        focus_dependency_update.commit(&mut element.focus_dependency);
        if focused_changed {
            element.focused.clear_bound_element_id(element.id);
            focused.set_bound_element_id(element.id);
            element.focused = focused;
        }

        changed
    }
}

impl TextField {
    fn resolve_style(
        &self,
        control_theme: Option<&Arc<dyn KuiControlTheme>>,
        style_context: &crate::responsive::StyleContext,
    ) -> TextFieldStyle {
        let mut resolved = control_theme
            .map(|theme| theme.text_field_with_context(style_context))
            .unwrap_or_default();

        let baseline = TextFieldStyle::default();
        if self.style.background != baseline.background {
            resolved.background = self.style.background;
        }
        if self.style.background_disabled != baseline.background_disabled {
            resolved.background_disabled = self.style.background_disabled;
        }
        if self.style.background_focused != baseline.background_focused {
            resolved.background_focused = self.style.background_focused;
        }
        if self.style.border != baseline.border {
            resolved.border = self.style.border;
        }
        if self.style.border_hovered != baseline.border_hovered {
            resolved.border_hovered = self.style.border_hovered;
        }
        if self.style.border_focused != baseline.border_focused {
            resolved.border_focused = self.style.border_focused;
        }
        if self.style.border_error != baseline.border_error {
            resolved.border_error = self.style.border_error;
        }
        if self.style.shadow != baseline.shadow {
            resolved.shadow = self.style.shadow.clone();
        }
        if self.style.shadow_hovered != baseline.shadow_hovered {
            resolved.shadow_hovered = self.style.shadow_hovered.clone();
        }
        if self.style.shadow_focused != baseline.shadow_focused {
            resolved.shadow_focused = self.style.shadow_focused.clone();
        }
        if self.style.shadow_error != baseline.shadow_error {
            resolved.shadow_error = self.style.shadow_error.clone();
        }
        if self.style.shadow_disabled != baseline.shadow_disabled {
            resolved.shadow_disabled = self.style.shadow_disabled.clone();
        }
        if self.style.text_color != baseline.text_color {
            resolved.text_color = self.style.text_color;
        }
        if self.style.text_color_focused != baseline.text_color_focused {
            resolved.text_color_focused = self.style.text_color_focused;
        }
        if self.style.placeholder_color != baseline.placeholder_color {
            resolved.placeholder_color = self.style.placeholder_color;
        }
        if self.style.disabled_text_color != baseline.disabled_text_color {
            resolved.disabled_text_color = self.style.disabled_text_color;
        }
        if self.style.selection_color != baseline.selection_color {
            resolved.selection_color = self.style.selection_color;
        }
        if self.style.padding != baseline.padding {
            resolved.padding = self.style.padding;
        }
        if self.style.min_size != baseline.min_size {
            resolved.min_size = self.style.min_size;
        }
        if self.style.corner_radius != baseline.corner_radius {
            resolved.corner_radius = self.style.corner_radius;
        }
        if self.style.font_size != baseline.font_size {
            resolved.font_size = self.style.font_size;
        }
        if self.style.font_family != baseline.font_family {
            resolved.font_family = self.style.font_family.clone();
        }
        resolved
    }
}
