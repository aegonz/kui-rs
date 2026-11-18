//! Single-line editable text field.

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use crate::accessibility::AccessibilityRole;
use crate::app::{ClipboardError, ClipboardService};
use crate::component::context::LayoutCtx;
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    Accessible, CommandProvider, Element, EventContext, EventHandler, EventOutcome, Focusable,
    InputEvent, Lifecycle,
};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::gesture::PointerId;
use crate::icon::{SymbolDocument, SymbolPalette};
use crate::input::{
    CursorStyle, Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey, PhysicalKeyCode,
};
#[cfg(test)]
use crate::interaction::FocusRestorePolicy;
use crate::interaction::{ElementId, PointerSession};
use crate::layout::{
    Align2, Axis, BoxConstraints, CornerRadii, EdgeInsets, Point, Rect, Size, Transform2D,
};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::reactive::dependency::DirectDependency;
use crate::render::{BoxStyle, RenderContext};
use crate::scheduler::FrameRegistration;
use crate::state::{Binding, FocusState};
#[cfg(test)]
use crate::style::{Color, Stroke};
use crate::style::{TextShaping, TextStyle};

mod accessibility;
mod builder;
mod filter;
mod state_machine;
mod style;
mod support;

pub use builder::TextField;
pub use filter::InputFilter;
use state_machine::{CaretBlinkState, SelectionDragHandler};
use style::OnChangeCallback;
pub use style::{TextFieldEscapeBehavior, TextFieldStyle};

impl Lifecycle for TextFieldElement {
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {
        self.value_dependency.detach();
        self.focus_dependency.detach();
        self.focused.clear_bound_element_id(self.id);
    }

    fn on_mount(&mut self, ctx: &mut MountContext) {
        if self.blink_state.is_none() {
            let state = CaretBlinkState::new(ctx.scheduler(), self.id, self.blink_epoch);
            state.set_focused(self.focused.is_focused(), self.blink_epoch);
            self.blink_state = Some(state);
        }

        if self.pointer_selection_ticker.is_none() {
            // Pointer-selection autoscroll: a Layout-lane registration on this
            // field, because the autoscroll advances inside `layout()`. Each
            // firing attributes a relayout to this field alone (PERF-06). It
            // stays paused until a pointer selection starts.
            let registration = ctx
                .on_frame(Lane::Layout, Activity::Essential, |_| ControlFlow::Continue)
                .endless();
            registration.pause();
            self.pointer_selection_ticker = Some(registration);
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.focused.clear_bound_element_id(self.id);
        self.blink_state = None;
        self.pointer_selection_ticker = None;
    }
}

impl EventHandler for TextFieldElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::FocusLost { .. } => {
                let was_focused = self.is_focused();
                self.focused.set_focused(false);
                if let Some(state) = &self.blink_state {
                    state.set_focused(false, state.scheduler.current_frame_time());
                }
                self.clear_pointer_selection();
                self.clear_selection();
                self.clear_ime_composition();
                self.reset_blink();
                if was_focused && let Some(on_blur) = &self.on_blur {
                    on_blur();
                }
                EventOutcome::redraw()
            }
            // PointerCaptureLost is a defensive reset. Normal matching
            // pointer-up and window-blur cleanup already end the cooperative
            // session; this also covers an explicit host-side capture loss.
            InputEvent::PointerCaptureLost { .. } => {
                self.finish_pointer_selection();
                EventOutcome::redraw()
            }
            InputEvent::MouseLeft { .. } => {
                self.hovered.set(false);
                EventOutcome::redraw()
            }
            _ if self.disabled => EventOutcome::ignored(),
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } if *button == MouseButton::Left && *pressed => {
                let cursor = Point::new(*x, *y);
                if !bounds.contains(cursor) {
                    return EventOutcome::ignored();
                }
                if let Some(reveal) = self.reveal_button_bounds(bounds.size) {
                    let local = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                    if reveal.contains(local) {
                        // Toggle the password reveal — text content (and therefore
                        // measured width / caret offsets) changes, so the field
                        // needs a re-layout pass.
                        return if self.toggle_password_reveal() {
                            EventOutcome::layout()
                        } else {
                            EventOutcome::handled()
                        };
                    }
                }
                if !ctx.request_session(PointerSession::cooperative(
                    PointerId::mouse_button(MouseButton::Left),
                    self.id,
                    cursor,
                    Box::new(SelectionDragHandler),
                )) {
                    return EventOutcome::ignored();
                }
                self.start_pointer_selection(*x, bounds);
                EventOutcome::capture_current(ctx)
            }
            // MouseMoved + MouseButton release during an active selection
            // drag are routed by the dispatcher to the active
            // `SelectionDragHandler` (in `interaction::session`); the
            // element only handles the press here.
            InputEvent::Keyboard { event, .. } => {
                let result = self.handle_keyboard(event);
                if result.needs_layout() {
                    self.see_value_measured_by_event();
                } else if result.needs_redraw() {
                    self.ensure_caret_visible(self.content_width_for_size(bounds.size));
                }
                result
            }
            InputEvent::ImeComposition {
                preedit, cursor, ..
            } => self.handle_ime_composition(preedit.clone(), *cursor),
            InputEvent::ImeCommit { text, .. } => {
                let result = self.handle_ime_commit(text);
                if result.needs_layout() {
                    self.see_value_measured_by_event();
                }
                result
            }
            InputEvent::ImeEnabled { .. } => EventOutcome::ignored(),
            InputEvent::ImeDisabled { .. } => {
                if self.clear_ime_composition() {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::ignored()
                }
            }
            InputEvent::FocusGained { .. } => {
                self.focused.set_focused(true);
                if let Some(state) = &self.blink_state {
                    state.set_focused(true, state.scheduler.current_frame_time());
                }
                self.reset_blink();
                if self.select_all_on_focus {
                    self.select_all();
                }
                EventOutcome::redraw()
            }
            InputEvent::PointerEntered { .. } => {
                self.hovered.set(true);
                EventOutcome::redraw()
            }
            _ => EventOutcome::ignored(),
        }
    }
}
#[cfg(test)]
use support::duration_until_next_caret_blink_transition;
use support::{
    TextFieldKeyAction, byte_index_for_grapheme, caret_blink_alpha, caret_index_for_x,
    caret_offsets_for_text, display_text, grapheme_count, grapheme_count_up_to_byte,
    text_field_key_action,
};

const CARET_WIDTH: f32 = 1.0;
const CARET_SCROLL_PADDING: f32 = 5.0;
/// Floor for the selection/caret band so the affordances stay visible
/// under degenerate styles (a sub-6px font shapes a line box thinner
/// than a legible caret).
const MIN_TEXT_BAND_HEIGHT: f32 = 8.0;
const CARET_BLINK_ON: Duration = Duration::from_millis(500);
const CARET_BLINK_PERIOD: Duration = Duration::from_secs(1);
/// Width reserved for the password reveal toggle (icon + click target).
const REVEAL_BUTTON_WIDTH: f32 = 22.0;
/// Gap between the text content area and the reveal toggle.
const REVEAL_BUTTON_GAP: f32 = 4.0;
/// Bootstrap Icons intrinsic eye icon size.
const REVEAL_ICON_SIZE: f32 = 18.0;
const POINTER_AUTO_SCROLL_BASE_SPEED: f32 = 120.0;
const POINTER_AUTO_SCROLL_SPEED_PER_PIXEL: f32 = 12.0;
const POINTER_AUTO_SCROLL_MAX_SPEED: f32 = 900.0;
const POINTER_AUTO_SCROLL_MAX_STEP: Duration = Duration::from_millis(50);

const BOOTSTRAP_EYE_FILL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" class="bi bi-eye-fill" viewBox="0 0 16 16">
  <path d="M10.5 8a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0"/>
  <path d="M0 8s3-5.5 8-5.5S16 8 16 8s-3 5.5-8 5.5S0 8 0 8m8 3.5a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7"/>
</svg>"#;

const BOOTSTRAP_EYE_SLASH_FILL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" class="bi bi-eye-slash-fill" viewBox="0 0 16 16">
  <path d="m10.79 12.912-1.614-1.615a3.5 3.5 0 0 1-4.474-4.474l-2.06-2.06C.938 6.278 0 8 0 8s3 5.5 8 5.5a7 7 0 0 0 2.79-.588M5.21 3.088A7 7 0 0 1 8 2.5c5 0 8 5.5 8 5.5s-.939 1.721-2.641 3.238l-2.062-2.062a3.5 3.5 0 0 0-4.474-4.474z"/>
  <path d="M5.525 7.646a2.5 2.5 0 0 0 2.829 2.829zm4.95.708-2.829-2.83a2.5 2.5 0 0 1 2.829 2.829zm3.171 6-12-12 .708-.708 12 12z"/>
</svg>"#;

/// Element backing [`TextField`].
pub struct TextFieldElement {
    id: ElementId,
    /// Lets a write to the value or to the focus state mark this field: the
    /// reconcile that follows reaches it, the field is measured again and a
    /// repaint boundary above it takes a new capture. A subscriber without
    /// flags cannot be marked.
    dirty: DirtyFlags,
    value: Binding<String>,
    value_dependency: DirectDependency,
    placeholder: String,
    secure: bool,
    disabled: bool,
    restore_focus_when_enabled: bool,
    error: bool,
    escape_behavior: TextFieldEscapeBehavior,
    select_all_on_focus: bool,
    hit_test_margin: EdgeInsets,
    focused: FocusState,
    focus_dependency: DirectDependency,
    hovered: Binding<bool>,
    style: TextFieldStyle,
    text_style: TextStyle,
    text_size: Size,
    last_value: String,
    caret_index: usize,
    selection_anchor: Option<usize>,
    selecting_with_pointer: bool,
    pointer_selection_local_x: f32,
    pointer_selection_last_tick: Option<Instant>,
    ime_preedit: String,
    ime_cursor: Option<(usize, usize)>,
    caret_offsets: Vec<f32>,
    horizontal_scroll: f32,
    /// When `secure`, set to `true` to render the actual text (toggled by the
    /// reveal button). Has no effect when `secure` is `false`.
    reveal_secure: bool,
    blink_epoch: Instant,
    blink_state: Option<Arc<CaretBlinkState>>,
    /// Pointer-selection autoscroll: a Layout-lane registration on this
    /// field, active while the user is pointer-selecting. Each firing
    /// re-lays this field alone (PERF-06), which advances the
    /// auto-scroll-while-dragging-past-the-edge path in `layout()`. Marked
    /// `endless` so `pump_until_idle` doesn't wait for it to settle.
    /// Resumed on [`Self::start_pointer_selection`], paused on
    /// [`Self::clear_pointer_selection`].
    pointer_selection_ticker: Option<FrameRegistration>,
    accessibility_role: Option<AccessibilityRole>,
    on_submit: Option<Arc<dyn Fn() + Send + Sync>>,
    on_cancel: Option<Arc<dyn Fn() + Send + Sync>>,
    on_blur: Option<Arc<dyn Fn() + Send + Sync>>,
    on_change: Option<OnChangeCallback>,
    submit_blurs: bool,
    input_filter: InputFilter,
    max_length: Option<usize>,
    on_nav_prev: Option<Arc<dyn Fn() + Send + Sync>>,
    on_nav_next: Option<Arc<dyn Fn() + Send + Sync>>,
    clipboard: Option<Arc<dyn ClipboardService>>,
}

impl TextFieldElement {
    /// Returns whether this field is focused according to its local state.
    #[inline]
    pub fn is_focused(&self) -> bool {
        self.focused.is_focused()
    }

    /// Returns whether the cursor is currently hovering over the field.
    #[inline]
    pub fn is_hovered(&self) -> bool {
        self.hovered.try_get().unwrap_or(false)
    }

    /// Returns whether the value should be rendered as a mask right now.
    ///
    /// `secure` controls whether masking is *available*; `reveal_secure` lets
    /// the user click the reveal toggle to see the plaintext while still
    /// keeping the field configured as a password input.
    #[inline]
    fn effective_secure(&self) -> bool {
        self.secure && !self.reveal_secure
    }

    /// Returns whether this field should render the password reveal toggle.
    #[inline]
    fn has_reveal_toggle(&self) -> bool {
        self.secure && !self.disabled
    }

    /// Returns whether the password is currently revealed (only meaningful for
    /// secure fields).
    #[inline]
    pub fn is_password_revealed(&self) -> bool {
        self.secure && self.reveal_secure
    }

    /// Returns the text that will be rendered for the current value.
    pub fn display_text(&self) -> String {
        display_text(
            &self.value.try_get().unwrap_or_default(),
            self.effective_secure(),
        )
    }

    fn text_for_render(&self) -> (String, bool) {
        if !self.ime_preedit.is_empty() && self.is_focused() {
            return (
                display_text(&self.value_with_preedit(), self.effective_secure()),
                false,
            );
        }

        let value = self.value.try_get().unwrap_or_default();
        if value.is_empty() {
            (self.placeholder.clone(), true)
        } else {
            (display_text(&value, self.effective_secure()), false)
        }
    }

    fn value_with_preedit(&self) -> String {
        let value = self.value.try_get().unwrap_or_default();
        let Some((start, end)) = self.selection_range() else {
            let byte_index = byte_index_for_grapheme(&value, self.caret_index);
            let mut composed = value;
            composed.insert_str(byte_index, &self.ime_preedit);
            return composed;
        };

        let start_byte = byte_index_for_grapheme(&value, start);
        let end_byte = byte_index_for_grapheme(&value, end);
        let mut composed = value;
        composed.replace_range(start_byte..end_byte, &self.ime_preedit);
        composed
    }

    fn preedit_insert_start(&self) -> usize {
        // Clamp the no-selection fallback against the LIVE value — an
        // external `Binding<String>` shrink may not have flowed through
        // rebuild/layout yet (audit J9; see `render_caret_index`).
        self.selection_range().map_or_else(
            || self.caret_index.min(self.value_grapheme_len()),
            |(start, _)| start,
        )
    }

    fn preedit_cursor_grapheme_offset(&self) -> usize {
        let Some((_, end)) = self.ime_cursor else {
            return grapheme_count(&self.ime_preedit);
        };
        grapheme_count_up_to_byte(&self.ime_preedit, end)
    }

    fn render_caret_index(&self) -> usize {
        if self.ime_preedit.is_empty() || !self.is_focused() {
            // Clamp against the LIVE value: an external
            // `Binding<String>` shrink can land between layout passes
            // (paint-only frames render before the next
            // rebuild/layout), and render reads the value live — the
            // caret must never point past the new grapheme count for
            // even one frame (audit J9). The stored `caret_index` is
            // clamped by the rebuild/layout that follows.
            self.caret_index.min(self.value_grapheme_len())
        } else {
            self.preedit_insert_start() + self.preedit_cursor_grapheme_offset()
        }
    }

    fn estimate_text_size(text: &str, style: &TextStyle) -> Size {
        let char_width = style.font_size * 0.6;
        let line_height = style.font_size * style.line_height;
        Size::new(grapheme_count(text) as f32 * char_width, line_height)
    }

    fn value_grapheme_len(&self) -> usize {
        grapheme_count(&self.value.try_get().unwrap_or_default())
    }

    fn clamp_caret_to_value(&mut self) {
        self.caret_index = self.caret_index.min(self.value_grapheme_len());
    }

    fn clamp_selection_to_value(&mut self) {
        let value_len = self.value_grapheme_len();
        if let Some(anchor) = self.selection_anchor {
            let clamped_anchor = anchor.min(value_len);
            self.selection_anchor = (clamped_anchor != self.caret_index).then_some(clamped_anchor);
        }
    }

    fn reset_blink(&mut self) {
        let now = self
            .blink_state
            .as_ref()
            .map_or_else(Instant::now, |s| s.scheduler.current_frame_time());
        self.blink_epoch = now;
        if let Some(state) = &self.blink_state {
            state.reset(now);
        }
    }

    fn caret_alpha_at(&self, now: Instant) -> f32 {
        if !self.is_focused() || self.disabled {
            return 0.0;
        }
        // A blink held by the activity policy (a background window) shows its
        // rest state: the caret drawn solid (kui-frame `Admission::Paused`).
        if self
            .blink_state
            .as_ref()
            .is_some_and(|state| state.is_resting())
        {
            return 1.0;
        }
        caret_blink_alpha(self.blink_epoch, now)
    }

    fn caret_text_width_for_index(&self, index: usize) -> f32 {
        self.caret_offsets
            .get(index)
            .copied()
            .unwrap_or_else(|| self.caret_offsets.last().copied().unwrap_or(0.0))
    }

    fn caret_text_width(&self) -> f32 {
        self.caret_text_width_for_index(self.render_caret_index())
    }

    fn selection_range(&self) -> Option<(usize, usize)> {
        let value_len = self.value_grapheme_len();
        let anchor = self.selection_anchor?.min(value_len);
        let caret = self.caret_index.min(value_len);
        if anchor == caret {
            None
        } else {
            Some((anchor.min(caret), anchor.max(caret)))
        }
    }

    fn clear_selection(&mut self) -> bool {
        if self.selection_anchor.take().is_some() {
            self.reset_blink();
            true
        } else {
            false
        }
    }

    fn clear_pointer_selection(&mut self) {
        self.selecting_with_pointer = false;
        if let Some(registration) = self.pointer_selection_ticker.as_ref() {
            registration.pause();
        }
        self.pointer_selection_last_tick = None;
    }

    fn select_all(&mut self) -> bool {
        let value_len = self.value_grapheme_len();
        if value_len == 0 {
            let changed = self.caret_index != 0 || self.selection_anchor.is_some();
            self.caret_index = 0;
            self.selection_anchor = None;
            if changed {
                self.reset_blink();
            }
            return changed;
        }

        let changed = self.caret_index != value_len || self.selection_anchor != Some(0);
        self.caret_index = value_len;
        self.selection_anchor = Some(0);
        if changed {
            self.reset_blink();
        }
        changed
    }

    fn content_width_for_size(&self, size: Size) -> f32 {
        let mut width = (size.width - self.style.padding.horizontal()).max(0.0);
        if self.has_reveal_toggle() {
            width = (width - REVEAL_BUTTON_WIDTH - REVEAL_BUTTON_GAP).max(0.0);
        }
        width
    }

    /// Bounds of the password reveal toggle (in local element coordinates).
    fn reveal_button_bounds(&self, size: Size) -> Option<Rect> {
        if !self.has_reveal_toggle() || size.width <= 0.0 || size.height <= 0.0 {
            return None;
        }
        let right = size.width - self.style.padding.right;
        let left = (right - REVEAL_BUTTON_WIDTH).max(0.0);
        if right <= left {
            return None;
        }
        Some(Rect::from_xywh(left, 0.0, right - left, size.height))
    }

    /// Content rectangle (text area), excluding the reveal toggle when present.
    fn content_bounds_for_size(&self, size: Size) -> Rect {
        let bounds = Rect::new(Point::ZERO, size);
        let mut content = bounds.inset(self.style.padding);
        if self.has_reveal_toggle() {
            let new_width = (content.size.width - REVEAL_BUTTON_WIDTH - REVEAL_BUTTON_GAP).max(0.0);
            content.size.width = new_width;
        }
        content
    }

    /// Toggle whether the password value is rendered as plaintext.
    /// Only effective for secure fields. Returns whether the state actually changed.
    fn toggle_password_reveal(&mut self) -> bool {
        if !self.has_reveal_toggle() {
            return false;
        }
        self.reveal_secure = !self.reveal_secure;
        self.reset_blink();
        true
    }

    fn ensure_caret_visible(&mut self, content_width: f32) {
        if content_width <= 0.0 || self.value_grapheme_len() == 0 {
            self.horizontal_scroll = 0.0;
            return;
        }

        // When the entire text fits inside the content area, no horizontal
        // scroll is needed regardless of where the caret sits. The caret
        // renderer already clamps the cursor x to `content_bounds.right -
        // CARET_WIDTH` so a caret at the very end of fitting text still
        // displays inside the content rect; reserving that pixel here would
        // force a multi-pixel scroll the moment the field auto-sizes around
        // its text, clipping the leading characters. See
        // `text_fits_in_field_keeps_scroll_zero_with_caret_at_end` and
        // `tight_field_at_text_width_does_not_scroll_leading_characters`.
        if self.text_size.width <= content_width {
            self.horizontal_scroll = 0.0;
            return;
        }

        let caret_x = self.caret_text_width();
        let visible_left = self.horizontal_scroll + CARET_SCROLL_PADDING;
        let visible_right =
            self.horizontal_scroll + (content_width - CARET_WIDTH - CARET_SCROLL_PADDING).max(0.0);

        if caret_x < visible_left {
            self.horizontal_scroll = (caret_x - CARET_SCROLL_PADDING).max(0.0);
        } else if caret_x > visible_right {
            self.horizontal_scroll =
                (caret_x + CARET_WIDTH + CARET_SCROLL_PADDING - content_width).max(0.0);
        }

        self.horizontal_scroll = self
            .horizontal_scroll
            .clamp(0.0, self.max_horizontal_scroll(content_width));
    }

    fn max_horizontal_scroll(&self, content_width: f32) -> f32 {
        (self.text_size.width + CARET_WIDTH + CARET_SCROLL_PADDING - content_width).max(0.0)
    }

    fn caret_index_for_local_x(&self, local_x: f32) -> usize {
        let text_x = (local_x - self.style.padding.left + self.horizontal_scroll).max(0.0);
        caret_index_for_x(&self.caret_offsets, text_x)
    }

    fn set_caret_index(&mut self, index: usize) -> bool {
        self.set_caret_index_extending_selection(index, false)
    }

    fn set_caret_index_extending_selection(
        &mut self,
        index: usize,
        extend_selection: bool,
    ) -> bool {
        let clamped = index.min(self.value_grapheme_len());
        let old_caret = self.caret_index;
        let old_anchor = self.selection_anchor;

        if extend_selection {
            if self.selection_anchor.is_none() && clamped != self.caret_index {
                self.selection_anchor = Some(self.caret_index);
            }
            self.caret_index = clamped;
            self.clamp_selection_to_value();
        } else {
            self.selection_anchor = None;
            self.caret_index = clamped;
        }

        let changed = self.caret_index != old_caret || self.selection_anchor != old_anchor;
        if changed {
            self.reset_blink();
        }
        changed
    }

    fn move_caret_left(&mut self, extend_selection: bool) -> bool {
        if !extend_selection && let Some((start, _)) = self.selection_range() {
            return self.set_caret_index(start);
        }

        self.set_caret_index_extending_selection(
            self.caret_index.saturating_sub(1),
            extend_selection,
        )
    }

    fn move_caret_right(&mut self, extend_selection: bool) -> bool {
        if !extend_selection && let Some((_, end)) = self.selection_range() {
            return self.set_caret_index(end);
        }

        self.set_caret_index_extending_selection(
            self.caret_index.saturating_add(1),
            extend_selection,
        )
    }

    fn start_pointer_selection(&mut self, x: f32, bounds: Rect) {
        let local_x = x - bounds.left();
        self.pointer_selection_local_x = local_x;
        self.pointer_selection_last_tick = None;
        let index = self.caret_index_for_local_x(local_x);
        self.caret_index = index;
        self.selection_anchor = Some(index);
        self.selecting_with_pointer = true;
        if let Some(registration) = self.pointer_selection_ticker.as_ref() {
            registration.resume();
        }
        self.reset_blink();
    }

    fn update_pointer_selection(&mut self, x: f32, bounds: Rect) -> bool {
        if !self.selecting_with_pointer {
            return false;
        }

        let local_x = x - bounds.left();
        self.pointer_selection_local_x = local_x;
        self.pointer_selection_last_tick = None;
        self.set_caret_index_extending_selection(self.caret_index_for_local_x(local_x), true)
    }

    fn update_pointer_selection_auto_scroll(&mut self, now: Instant, size: Size) -> bool {
        if !self.selecting_with_pointer {
            self.pointer_selection_last_tick = None;
            return false;
        }

        let content_bounds = self.content_bounds_for_size(size);
        let content_width = content_bounds.width();
        let max_scroll = self.max_horizontal_scroll(content_width);
        if max_scroll <= 0.0 {
            self.pointer_selection_last_tick = Some(now);
            return false;
        }

        let overflow = if self.pointer_selection_local_x < content_bounds.left() {
            self.pointer_selection_local_x - content_bounds.left()
        } else if self.pointer_selection_local_x > content_bounds.right() {
            self.pointer_selection_local_x - content_bounds.right()
        } else {
            self.pointer_selection_last_tick = Some(now);
            return false;
        };

        let previous_tick = self.pointer_selection_last_tick.replace(now);
        let Some(previous_tick) = previous_tick else {
            return false;
        };
        let elapsed = now
            .saturating_duration_since(previous_tick)
            .min(POINTER_AUTO_SCROLL_MAX_STEP);
        if elapsed.is_zero() {
            return false;
        }

        let speed = (POINTER_AUTO_SCROLL_BASE_SPEED
            + overflow.abs() * POINTER_AUTO_SCROLL_SPEED_PER_PIXEL)
            .min(POINTER_AUTO_SCROLL_MAX_SPEED);
        let delta = overflow.signum() * speed * elapsed.as_secs_f32();
        let previous_scroll = self.horizontal_scroll;
        self.horizontal_scroll = (self.horizontal_scroll + delta).clamp(0.0, max_scroll);
        let scroll_changed = self.horizontal_scroll != previous_scroll;
        let selection_changed = self.set_caret_index_extending_selection(
            self.caret_index_for_local_x(self.pointer_selection_local_x),
            true,
        );

        scroll_changed || selection_changed
    }

    fn finish_pointer_selection(&mut self) -> bool {
        if !self.selecting_with_pointer {
            return false;
        }

        self.clear_pointer_selection();
        if self.selection_range().is_none() {
            return self.clear_selection();
        }
        false
    }

    fn insert_text_at_caret(&mut self, text: &str) -> bool {
        if text.is_empty()
            || text
                .chars()
                .any(|c| c.is_control() || support::is_line_or_paragraph_separator(c))
        {
            return false;
        }

        let mut value = self.value.try_get().unwrap_or_default();
        let new_caret = if let Some((start, end)) = self.selection_range() {
            let start_byte = byte_index_for_grapheme(&value, start);
            let end_byte = byte_index_for_grapheme(&value, end);
            value.replace_range(start_byte..end_byte, text);
            start + grapheme_count(text)
        } else {
            let byte_index = byte_index_for_grapheme(&value, self.caret_index);
            value.insert_str(byte_index, text);
            self.caret_index + grapheme_count(text)
        };
        // Reject the edit if it would push the value past the configured
        // grapheme cap. Checked on the whole prospective value (like the
        // input filter) so a pasted run can't slip past the limit.
        if let Some(max) = self.max_length
            && grapheme_count(&value) > max
        {
            return false;
        }
        // Reject the edit if the prospective value violates the field's
        // input filter. Checking the whole candidate (not the single
        // inserted run) is what makes "at most one decimal point" hold
        // and lets a pasted run validate as a unit. A rejected edit
        // leaves the caret and any selection untouched.
        if !self.input_filter.accepts(&value) {
            return false;
        }
        self.caret_index = new_caret;
        self.selection_anchor = None;
        self.set_value(value);
        self.reset_blink();
        true
    }

    /// Write a new value to the bound binding and fire `on_change`.
    ///
    /// Used by every user-driven mutation path (keystroke, IME commit,
    /// escape-clear, backspace, delete). Programmatic writes to the
    /// underlying `Binding<String>` from outside the field bypass this
    /// helper, which is intentional — only the field's own input handlers
    /// should fire the change callback.
    fn set_value(&mut self, value: String) {
        self.value.set(value.clone());
        if let Some(cb) = &self.on_change {
            cb(&value);
        }
    }

    /// Takes the bound value as the one this field has seen. An event whose
    /// outcome asks for layout has the field measured by that layout, so the
    /// reconcile woken by the write of the same event has no change to report
    /// and the container does no tree-wide work for the edit a second time.
    /// An edit that asks for no layout is left for that reconcile to report.
    fn see_value_measured_by_event(&mut self) {
        self.last_value = self.value.try_get().unwrap_or_default();
    }

    fn set_ime_composition(&mut self, preedit: String, cursor: Option<(usize, usize)>) -> bool {
        let cursor = cursor.map(|(start, end)| {
            let len = preedit.len();
            (start.min(len), end.min(len))
        });
        if self.ime_preedit == preedit && self.ime_cursor == cursor {
            return false;
        }

        self.ime_preedit = preedit;
        self.ime_cursor = cursor;
        self.reset_blink();
        true
    }

    fn clear_ime_composition(&mut self) -> bool {
        if self.ime_preedit.is_empty() && self.ime_cursor.is_none() {
            return false;
        }
        self.ime_preedit.clear();
        self.ime_cursor = None;
        self.reset_blink();
        true
    }

    fn clear_value(&mut self) -> bool {
        let value = self.value.try_get().unwrap_or_default();
        let had_value = !value.is_empty();
        if had_value {
            self.set_value(String::new());
        }

        let caret_changed = self.caret_index != 0 || self.selection_anchor.is_some();
        self.caret_index = 0;
        self.selection_anchor = None;
        let composition_changed = self.clear_ime_composition();

        if had_value || caret_changed || composition_changed {
            self.reset_blink();
            true
        } else {
            false
        }
    }

    fn handle_escape_key(&mut self) -> EventOutcome {
        match self.escape_behavior {
            TextFieldEscapeBehavior::Ignore => EventOutcome::ignored(),
            TextFieldEscapeBehavior::Clear => {
                if self.clear_value() {
                    EventOutcome::layout()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldEscapeBehavior::ClearOrBlur => {
                if !self.value.try_get().unwrap_or_default().is_empty()
                    || !self.ime_preedit.is_empty()
                    || self.ime_cursor.is_some()
                {
                    if self.clear_value() {
                        EventOutcome::layout()
                    } else {
                        EventOutcome::handled()
                    }
                } else {
                    EventOutcome::clear_focus()
                }
            }
        }
    }

    fn handle_ime_composition(
        &mut self,
        preedit: String,
        cursor: Option<(usize, usize)>,
    ) -> EventOutcome {
        if self.disabled || !self.is_focused() {
            return EventOutcome::ignored();
        }

        if self.set_ime_composition(preedit, cursor) {
            EventOutcome::layout()
        } else {
            EventOutcome::handled()
        }
    }

    fn handle_ime_commit(&mut self, text: &str) -> EventOutcome {
        if self.disabled || !self.is_focused() {
            return EventOutcome::ignored();
        }

        let had_preedit = self.clear_ime_composition();
        if self.insert_text_at_caret(text) || had_preedit {
            EventOutcome::layout()
        } else {
            EventOutcome::handled()
        }
    }

    fn delete_selection(&mut self) -> bool {
        let Some((start, end)) = self.selection_range() else {
            return false;
        };

        let mut value = self.value.try_get().unwrap_or_default();
        let start_byte = byte_index_for_grapheme(&value, start);
        let end_byte = byte_index_for_grapheme(&value, end);
        value.replace_range(start_byte..end_byte, "");
        self.caret_index = start;
        self.selection_anchor = None;
        self.set_value(value);
        self.reset_blink();
        true
    }

    /// The currently selected substring, or `None` when nothing is selected.
    fn selected_text(&self) -> Option<String> {
        let (start, end) = self.selection_range()?;
        let value = self.value.try_get().unwrap_or_default();
        let start_byte = byte_index_for_grapheme(&value, start);
        let end_byte = byte_index_for_grapheme(&value, end);
        Some(value[start_byte..end_byte].to_string())
    }

    /// Copy the selection to the clipboard. Suppressed on secure fields.
    fn copy_selection(&self) -> EventOutcome {
        if self.secure {
            return EventOutcome::ignored();
        }
        let Some(text) = self.selected_text() else {
            return EventOutcome::ignored();
        };
        if let Some(clipboard) = &self.clipboard
            && let Err(err) = clipboard.write_text(&text)
        {
            tracing::warn!("clipboard write failed during copy: {err}");
        }
        EventOutcome::handled()
    }

    /// Cut the selection: copy then delete. Suppressed on secure fields.
    fn cut_selection(&mut self) -> EventOutcome {
        if self.secure {
            return EventOutcome::ignored();
        }
        let Some(text) = self.selected_text() else {
            return EventOutcome::ignored();
        };
        if let Some(clipboard) = &self.clipboard
            && let Err(err) = clipboard.write_text(&text)
        {
            tracing::warn!("clipboard write failed during cut: {err}");
        }
        if self.delete_selection() {
            EventOutcome::layout()
        } else {
            EventOutcome::handled()
        }
    }

    /// Paste sanitized clipboard text at the caret (replacing any selection).
    fn paste_from_clipboard(&mut self) -> EventOutcome {
        let Some(clipboard) = self.clipboard.clone() else {
            return EventOutcome::ignored();
        };
        let text = match clipboard.read_text() {
            Ok(text) => text,
            Err(ClipboardError::Empty) => return EventOutcome::ignored(),
            Err(err) => {
                tracing::warn!("clipboard read failed during paste: {err}");
                return EventOutcome::ignored();
            }
        };
        let sanitized = support::sanitize_for_single_line(&text);
        if self.insert_text_at_caret(&sanitized) {
            EventOutcome::layout()
        } else {
            EventOutcome::ignored()
        }
    }

    fn remove_previous_char(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }

        if self.caret_index == 0 {
            return false;
        }

        let mut value = self.value.try_get().unwrap_or_default();
        let end = byte_index_for_grapheme(&value, self.caret_index);
        let start = byte_index_for_grapheme(&value, self.caret_index - 1);
        value.replace_range(start..end, "");
        self.caret_index -= 1;
        self.set_value(value);
        self.reset_blink();
        true
    }

    fn remove_char_at_caret(&mut self) -> bool {
        if self.delete_selection() {
            return true;
        }

        if self.caret_index >= self.value_grapheme_len() {
            return false;
        }

        let mut value = self.value.try_get().unwrap_or_default();
        let start = byte_index_for_grapheme(&value, self.caret_index);
        let end = byte_index_for_grapheme(&value, self.caret_index + 1);
        value.replace_range(start..end, "");
        self.set_value(value);
        self.reset_blink();
        true
    }

    fn handle_keyboard(&mut self, event: &KeyboardEvent) -> EventOutcome {
        if self.disabled || !self.is_focused() {
            return EventOutcome::ignored();
        }

        let KeyboardEvent::Pressed {
            key,
            physical_key,
            modifiers,
            repeat,
            text,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };

        if is_unmodified_escape(key, *physical_key, modifiers, *repeat) {
            if let Some(on_cancel) = &self.on_cancel {
                on_cancel();
                return EventOutcome::handled();
            }
            return self.handle_escape_key();
        }

        match text_field_key_action(key, *physical_key, modifiers) {
            TextFieldKeyAction::SelectAll => {
                if self.select_all() {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::Submit => {
                if let Some(on_submit) = &self.on_submit {
                    on_submit();
                }
                if self.submit_blurs {
                    EventOutcome::clear_focus()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::Backspace => {
                if self.caret_index == 0
                    && self.selection_range().is_none()
                    && let Some(cb) = &self.on_nav_prev
                {
                    cb();
                    return EventOutcome::handled();
                }
                if self.remove_previous_char() {
                    EventOutcome::layout()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::Delete => {
                if self.remove_char_at_caret() {
                    EventOutcome::layout()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::MoveLeft => {
                if !modifiers.shift
                    && self.caret_index == 0
                    && self.selection_range().is_none()
                    && let Some(cb) = &self.on_nav_prev
                {
                    cb();
                    return EventOutcome::handled();
                }
                if self.move_caret_left(modifiers.shift) {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::MoveRight => {
                if !modifiers.shift
                    && self.caret_index == self.value_grapheme_len()
                    && self.selection_range().is_none()
                    && let Some(cb) = &self.on_nav_next
                {
                    cb();
                    return EventOutcome::handled();
                }
                if self.move_caret_right(modifiers.shift) {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::Home => {
                if self.set_caret_index_extending_selection(0, modifiers.shift) {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::End => {
                if self
                    .set_caret_index_extending_selection(self.value_grapheme_len(), modifiers.shift)
                {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::handled()
                }
            }
            TextFieldKeyAction::TextInput if !modifiers.command_or_control() => {
                if let Some(text) = text {
                    if self.insert_text_at_caret(text) {
                        EventOutcome::layout()
                    } else {
                        EventOutcome::ignored()
                    }
                } else {
                    EventOutcome::ignored()
                }
            }
            TextFieldKeyAction::TextInput => EventOutcome::ignored(),
        }
    }
}

fn is_unmodified_escape(
    key: &Key,
    physical_key: PhysicalKey,
    modifiers: &Modifiers,
    repeat: bool,
) -> bool {
    !repeat
        && *modifiers == Modifiers::empty()
        && (matches!(key, Key::Named(NamedKey::Escape))
            || matches!(physical_key, PhysicalKey::Code(PhysicalKeyCode::Escape)))
}

impl Element for TextFieldElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let mut text_style = TextStyle::default()
            .font_size(self.style.font_size)
            .color(self.style.text_color)
            .align(Align2::LEFT_TOP)
            .max_lines(1);

        // An explicit style font family (e.g. a mono face) wins over the
        // ambient default. Applied to the single `text_style` that drives
        // measurement, caret offsets, the value text, and the placeholder,
        // so they all stay glyph-consistent.
        if let Some(family) = &self.style.font_family {
            text_style.font_family = Some(family.clone());
        }

        if text_style.font_family.is_none()
            && let Some(default) = ctx.get::<crate::text::DefaultFontFamily>()
        {
            text_style.font_family = Some(default.name().to_string());
        }

        // Disable ligatures/contextual substitutions for password masks so the
        // mask character renders identically regardless of count (some fonts
        // substitute repeated `*` or `•` runs into a single composite glyph).
        if self.secure {
            text_style.shaping = TextShaping::Basic;
        }

        let (text, _) = self.text_for_render();
        let measured = if let Some(measurer) = ctx.get::<crate::text::TextMeasurer>() {
            measurer.measure(&text, &text_style, None)
        } else {
            Self::estimate_text_size(&text, &text_style)
        };

        let value_text = if !self.ime_preedit.is_empty() && self.is_focused() {
            display_text(&self.value_with_preedit(), self.effective_secure())
        } else {
            self.display_text()
        };
        self.caret_offsets = if let Some(measurer) = ctx.get::<crate::text::TextMeasurer>() {
            measurer.caret_offsets(&value_text, &text_style, None)
        } else {
            caret_offsets_for_text(&value_text, &text_style, |prefix, style| {
                Self::estimate_text_size(prefix, style).width
            })
        };
        self.clamp_caret_to_value();
        self.text_style = text_style;
        self.text_size = measured;

        let intrinsic = Size::new(
            (measured.width + self.style.padding.horizontal()).max(self.style.min_size.width),
            (measured.height + self.style.padding.vertical()).max(self.style.min_size.height),
        );
        // Width fills the proposed extent — TextField is variable-width by
        // design, matching Slider/Progress and how `<input>` behaves on the
        // web. Height never stretches: a parent `Exact(44)` should NOT make a
        // 34-tall field grow to 44, mirroring the Button intrinsic-height
        // contract. Treat a tight height as `AtMost` for the cross axis by
        // clamping the intrinsic to the bounded max rather than letting
        // `constrain` raise it to a tight `min`.
        let width = constraints.constrain_width(intrinsic.width);
        let height = if constraints.has_bounded_height() {
            intrinsic.height.min(constraints.max.height)
        } else {
            intrinsic.height
        };
        // layout-v2: width fills (raise to min is fine — variable-width by
        // design), but height must NOT be raised to a tight constraint min:
        // a parent `Exact(_, 200)` is a CEILING, not a contract, so a ~34-tall
        // field stays ~34, mirroring the Button intrinsic-height contract.
        // `constraints.constrain` would re-raise the height to the tight min,
        // so clamp the height against the max only here.
        let resolved = Size::new(width, height.min(constraints.max.height));
        self.update_pointer_selection_auto_scroll(ctx.animation_time(), resolved);
        self.ensure_caret_visible(self.content_width_for_size(resolved));
        resolved
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.render_at(ctx, size, ctx.animation_time());
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        // Asymmetric ceiling sizing (mirrors `layout`): the HEIGHT axis treats
        // a tight `Exact` as a ceiling — a parent `Exact(_, 44)` does NOT make a
        // ~28-tall field grow to 44 (see the height clamp in `layout`). The
        // WIDTH axis is variable-width by design (like an `<input>`) and fills
        // a tight constraint, so it is NOT a ceiling. A `Frame` may therefore
        // re-propose `Exact` on width to fill the field, but must not on height.
        matches!(axis, Axis::Vertical)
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
            CursorStyle::Text
        })
    }

    fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
        // The reveal toggle is a clickable affordance, not text content,
        // so it should pop the standard pointer cursor instead of the
        // I-beam. Disabled fields fall through to NotAllowed below.
        if !self.disabled
            && let Some(reveal) = self.reveal_button_bounds(bounds.size)
            && reveal.contains(local_pos)
        {
            return Some(CursorStyle::Pointer);
        }
        self.cursor_style()
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        self.hit_test_margin
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }
}

impl TextFieldElement {
    /// Vertical band a text affordance (selection highlight, caret)
    /// occupies, in field-local coordinates: the shaped line box anchored
    /// at `text_y`, intersected with the content box — the same clip the
    /// glyph pass renders under, so the band covers exactly the pixels
    /// the line can paint. Both edges clamp: a field squeezed below its
    /// intrinsic height keeps the baseline + descender rows covered
    /// instead of surrendering them from the bottom. Marking is
    /// line-box-sized, not content-box-sized — a tall field centers a
    /// line-height band on the text rather than stretching it across the
    /// padding box (Flutter's `preferredLineHeight` caret and Chromium's
    /// line-box selection rects follow the same rule). `None` when the
    /// band is fully clipped (degenerate content box): no glyph pixel is
    /// visible, so there is nothing to mark.
    fn text_line_band(&self, content_bounds: Rect, text_y: f32) -> Option<(f32, f32)> {
        let line_box_height = self.text_size.height.max(MIN_TEXT_BAND_HEIGHT);
        let top = text_y.max(content_bounds.top());
        let bottom = (text_y + line_box_height).min(content_bounds.bottom());
        (bottom > top).then_some((top, bottom - top))
    }

    /// The rectangle the caret is drawn in, in the field's own coordinates,
    /// for the field laid out at `size`: `render_at` fills it while the
    /// caret blinks on, and the OS input method opens its candidate window
    /// at it. `None` when the field has no area or its text band is clipped
    /// away.
    fn caret_rect_in(&self, size: Size) -> Option<Rect> {
        if size.width <= 0.0 || size.height <= 0.0 {
            return None;
        }
        let content_bounds = self.content_bounds_for_size(size);
        let text_y = content_bounds.top() + (content_bounds.height() - self.text_size.height) * 0.5;
        let (band_top, band_height) = self.text_line_band(content_bounds, text_y)?;
        let min_x = content_bounds.left();
        let max_x = (content_bounds.right() - CARET_WIDTH).max(min_x);
        let cursor_x = (content_bounds.left() + self.caret_text_width() - self.horizontal_scroll)
            .clamp(min_x, max_x);
        Some(Rect::from_xywh(
            cursor_x,
            band_top,
            CARET_WIDTH,
            band_height,
        ))
    }

    fn selection_rect(&self, content_bounds: Rect, text_y: f32) -> Option<Rect> {
        let (start, end) = self.selection_range()?;
        let start_x =
            content_bounds.left() + self.caret_text_width_for_index(start) - self.horizontal_scroll;
        let end_x =
            content_bounds.left() + self.caret_text_width_for_index(end) - self.horizontal_scroll;
        let left = start_x.min(end_x).max(content_bounds.left());
        let right = start_x.max(end_x).min(content_bounds.right());
        if right <= left {
            return None;
        }

        let (band_top, band_height) = self.text_line_band(content_bounds, text_y)?;
        Some(Rect::from_xywh(left, band_top, right - left, band_height))
    }

    fn render_at(&self, ctx: &mut RenderContext, size: Size, now: Instant) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }

        let bounds = Rect::new(Point::ZERO, size);
        let focused = self.is_focused();
        let hovered = self.is_hovered();
        let ink = if focused {
            self.style.text_color_focused
        } else {
            self.style.text_color
        };
        // Background precedence: disabled > focused > default (no error or
        // hover background variants exist).
        let fill = if self.disabled {
            self.style.background_disabled
        } else if focused {
            self.style.background_focused
        } else {
            self.style.background
        };
        // Priority: error > focused > hovered > default. Hover is
        // suppressed when disabled so a non-interactive field doesn't
        // hint at being interactive.
        let stroke = if self.error {
            self.style.border_error
        } else if focused {
            self.style.border_focused
        } else if hovered && !self.disabled {
            self.style.border_hovered
        } else {
            self.style.border
        };
        // Same precedence for shadows: disabled > error > focused > hovered > default.
        let shadows = if self.disabled {
            &self.style.shadow_disabled
        } else if self.error {
            &self.style.shadow_error
        } else if focused {
            &self.style.shadow_focused
        } else if hovered {
            &self.style.shadow_hovered
        } else {
            &self.style.shadow
        };

        ctx.draw_rect(
            bounds,
            &BoxStyle::new()
                .fill(fill)
                .stroke(stroke)
                .corner_radii(CornerRadii::all(self.style.corner_radius))
                .shadows(shadows.clone()),
        );

        let (text, is_placeholder) = self.text_for_render();
        let content_bounds = self.content_bounds_for_size(size);
        // Line-box top: centered on the content box. A field squeezed
        // below its intrinsic height overflows the padding band
        // symmetrically; the glyph pass clips the overflow to
        // `content_bounds`, and `text_line_band` mirrors that clip for
        // the selection highlight and the caret.
        let text_y = content_bounds.top() + (content_bounds.height() - self.text_size.height) * 0.5;
        if !text.is_empty() {
            let mut text_style = self.text_style.clone();
            text_style.color = if self.disabled {
                self.style.disabled_text_color
            } else if is_placeholder {
                self.style.placeholder_color
            } else {
                ink
            };

            let text_width = self.text_size.width.max(content_bounds.width());
            let text_bounds = Rect::from_xywh(
                content_bounds.left() - self.horizontal_scroll,
                text_y,
                text_width,
                content_bounds.height(),
            );
            ctx.with_clip(content_bounds, |ctx| {
                if focused
                    && !is_placeholder
                    && self.ime_preedit.is_empty()
                    && let Some(selection_rect) = self.selection_rect(content_bounds, text_y)
                {
                    ctx.fill_rect(selection_rect, self.style.selection_color);
                }
                ctx.draw_text(&text, text_bounds.origin, &text_style);
            });
        }

        if self.selection_range().is_none() || !self.ime_preedit.is_empty() {
            let alpha = self.caret_alpha_at(now);
            if alpha > 0.0
                && let Some(caret) = self.caret_rect_in(size)
            {
                ctx.fill_rect(caret, ink.with_alpha_factor(alpha));
            }
        }

        if let Some(reveal) = self.reveal_button_bounds(size) {
            self.render_reveal_icon(ctx, reveal);
        }
    }

    /// Render the Bootstrap eye reveal toggle as native filled vector paths.
    fn render_reveal_icon(&self, ctx: &mut RenderContext, button: Rect) {
        let color = if self.reveal_secure {
            self.style.text_color
        } else {
            self.style.placeholder_color
        };

        let document = if self.reveal_secure {
            bootstrap_eye_slash_icon()
        } else {
            bootstrap_eye_icon()
        };
        let document_size = document.size();
        let scale = (REVEAL_ICON_SIZE / document_size.width)
            .min(REVEAL_ICON_SIZE / document_size.height)
            .min(button.width() / document_size.width)
            .min(button.height() / document_size.height);
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }

        let icon_size = Size::new(document_size.width * scale, document_size.height * scale);
        let origin = Point::new(
            button.left() + (button.width() - icon_size.width) * 0.5,
            button.top() + (button.height() - icon_size.height) * 0.5,
        );
        let Ok(primitives) =
            document.primitives_for_variant(None, SymbolPalette::monochrome(color))
        else {
            return;
        };

        let transform =
            Transform2D::from_translation(origin).then(&Transform2D::scale_uniform(scale));
        ctx.with_transform(transform, |ctx| {
            for primitive in &primitives {
                ctx.draw_primitive(primitive);
            }
        });
    }
}

fn bootstrap_eye_icon() -> &'static SymbolDocument {
    static ICON: OnceLock<SymbolDocument> = OnceLock::new();
    ICON.get_or_init(|| {
        SymbolDocument::from_svg(BOOTSTRAP_EYE_FILL_SVG)
            .expect("Bootstrap eye-fill SVG should parse as a static icon")
    })
}

fn bootstrap_eye_slash_icon() -> &'static SymbolDocument {
    static ICON: OnceLock<SymbolDocument> = OnceLock::new();
    ICON.get_or_init(|| {
        SymbolDocument::from_svg(BOOTSTRAP_EYE_SLASH_FILL_SVG)
            .expect("Bootstrap eye-slash-fill SVG should parse as a static icon")
    })
}

#[cfg(test)]
mod tests;
