//! Search-input composite built on [`TextField`].
//!
//! `SearchField` is a thin semantic alias around [`TextField`] that:
//!
//! - Defaults the placeholder to `"Search"`.
//! - Defaults Escape behavior to clear-or-blur, so users can clear the
//!   active query with one keystroke.
//! - Re-roles the AT node as [`AccessibilityRole::SearchField`] so screen
//!   readers announce the field as a search input rather than a generic text
//!   field.
//!
//! Visual chrome (search icon, clear "x" affordance) is intentionally
//! deferred until a concrete style consumer asks for it. The Escape-clears
//! behavior already covers the common UX without a click target.

use std::sync::Arc;

use crate::accessibility::AccessibilityRole;
use crate::component::{
    BuildContext, TextField, TextFieldElement, TextFieldEscapeBehavior, TextFieldStyle, View,
};
use crate::state::{Binding, FocusState};

/// Composite search-input field.
pub struct SearchField {
    value: Binding<String>,
    placeholder: String,
    disabled: bool,
    style: Option<TextFieldStyle>,
    escape_behavior: TextFieldEscapeBehavior,
    focused: Option<FocusState>,
    on_submit: Option<Arc<dyn Fn() + Send + Sync>>,
    on_clear: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl SearchField {
    /// Create a search field bound to a string value.
    pub fn new(value: Binding<String>) -> Self {
        Self {
            value,
            placeholder: "Search".to_string(),
            disabled: false,
            style: None,
            escape_behavior: TextFieldEscapeBehavior::ClearOrBlur,
            focused: None,
            on_submit: None,
            on_clear: None,
        }
    }

    /// Override the placeholder text.
    #[must_use]
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Disable the field.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Override the visual style.
    #[must_use]
    pub fn style(mut self, style: TextFieldStyle) -> Self {
        self.style = Some(style);
        self
    }

    /// Override Escape behavior. Defaults to
    /// [`TextFieldEscapeBehavior::ClearOrBlur`].
    #[must_use]
    pub fn escape_behavior(mut self, behavior: TextFieldEscapeBehavior) -> Self {
        self.escape_behavior = behavior;
        self
    }

    /// Bind external focus state for programmatic focus control.
    #[must_use]
    pub fn focus_state(mut self, focused: FocusState) -> Self {
        self.focused = Some(focused);
        self
    }

    /// Callback invoked when the user submits (presses Enter).
    #[must_use]
    pub fn on_submit<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_submit = Some(Arc::new(f));
        self
    }

    /// Callback invoked when the user clears the field via the configured
    /// Escape behavior.
    ///
    /// Fires only when the value transitioned from non-empty to empty as a
    /// result of the cancel action.
    #[must_use]
    pub fn on_clear<F>(mut self, f: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.on_clear = Some(Arc::new(f));
        self
    }

    fn make_text_field(&self) -> TextField {
        let mut field = TextField::new(self.value.clone())
            .placeholder(self.placeholder.clone())
            .disabled(self.disabled)
            .escape_behavior(self.escape_behavior)
            .accessibility_role(AccessibilityRole::SearchField);
        if let Some(style) = &self.style {
            field = field.style(style.clone());
        }
        if let Some(focused) = &self.focused {
            field = field.focus_state(focused.clone());
        }
        if let Some(on_submit) = &self.on_submit {
            let cb = on_submit.clone();
            field = field.on_submit(move || cb());
        }
        if let Some(on_clear) = &self.on_clear {
            let cb = on_clear.clone();
            let value = self.value.clone();
            field = field.on_cancel(move || {
                if value.try_get().is_some_and(|current| !current.is_empty()) {
                    cb();
                }
            });
        }
        field
    }
}

impl View for SearchField {
    type Element = TextFieldElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        self.make_text_field().build(ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.make_text_field().rebuild(element, ctx)
    }
}

#[cfg(test)]
mod tests;
