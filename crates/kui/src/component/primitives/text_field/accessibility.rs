//! `Accessible`, `Focusable`, and `CommandProvider` impls for `TextFieldElement`.

use unicode_segmentation::UnicodeSegmentation;

use crate::accessibility::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityNode, AccessibilityRole,
    AccessibilityState, AccessibilityTextSelection, RolePayload,
};
use crate::component::traits::{
    Accessible, CommandContext, CommandProvider, EventOutcome, Focusable,
};
use crate::input::{
    Command, CommandBinding, Key, Modifiers, PhysicalKey, PhysicalKeyCode, Shortcut,
};
use crate::interaction::{FocusBehavior, FocusRestorePolicy};
use crate::layout::{Rect, Size};
use crate::state::FocusRequest;

use super::TextFieldElement;
use super::support::display_text;

impl TextFieldElement {
    /// The text AT perceives: the committed value, masked for secure
    /// fields so a screen reader can never speak the secret.
    fn accessibility_text(&self) -> String {
        let value = self.value.try_get().unwrap_or_default();
        if self.secure {
            display_text(&value, true)
        } else {
            value
        }
    }
}

impl Accessible for TextFieldElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let role = self.accessibility_role.unwrap_or(if self.secure {
            AccessibilityRole::PasswordField
        } else {
            AccessibilityRole::TextField
        });
        let mut node = AccessibilityNode::new(role)
            .element_id(self.id)
            // Always expose the value — an empty field must still report
            // `""` so AT can announce the (empty) edit target.
            .value(self.accessibility_text())
            .state(AccessibilityState {
                focused: self.is_focused(),
                selected: self.selection_range().is_some(),
                toggled: None,
                expanded: None,
                multiselectable: false,
                disabled: self.disabled,
            })
            .action(AccessibilityAction::Focus);
        if !self.disabled {
            node = node.action(AccessibilityAction::SetValue);
        }

        if !self.placeholder.is_empty() {
            node = node.name(self.placeholder.clone());
        }

        // Caret/selection anchored into the single TextRun emitted by
        // `accessibility_virtual_children` (audit C-029). `caret_index` /
        // `selection_anchor` are grapheme indices — exactly AccessKit's
        // "character" unit. A caret with no selection is a collapsed
        // range (anchor == focus).
        let len = self.value_grapheme_len();
        let caret = self.caret_index.min(len);
        let anchor = self.selection_anchor.map_or(caret, |a| a.min(len));
        node = node.text_selection(AccessibilityTextSelection {
            anchor_run: 0,
            anchor_character: anchor,
            focus_run: 0,
            focus_character: caret,
        });

        Some(node)
    }

    fn accessibility_virtual_children(&self, bounds: Rect) -> Vec<AccessibilityNode> {
        // One TextRun spanning the whole single-line value (audit C-029).
        // This is what flips accesskit_consumer's `supports_text_ranges()`
        // — the gate macOS consults before offering value-setting and
        // read-by-character. Character lengths come straight from grapheme
        // segmentation; per-character positions/widths are optional in
        // AccessKit and would need the text-layout bridge, so they are
        // deferred (magnifier caret-tracking degrades, text access works).
        let text = self.accessibility_text();
        let character_lengths: Vec<u8> = text
            .graphemes(true)
            .map(|g| u8::try_from(g.len()).unwrap_or(u8::MAX))
            .collect();
        // Word starts per AccessKit's convention: trailing whitespace
        // belongs to the preceding word, leading whitespace is its own
        // word. Starts beyond the u8 wire cap are dropped (degrades word
        // navigation past character 255 on one line, nothing else).
        let mut word_starts = Vec::new();
        let mut prev_was_whitespace = true;
        for (index, grapheme) in text.graphemes(true).enumerate() {
            let is_whitespace = grapheme.chars().all(char::is_whitespace);
            if (index == 0 || (prev_was_whitespace && !is_whitespace))
                && let Ok(start) = u8::try_from(index)
            {
                word_starts.push(start);
            }
            prev_was_whitespace = is_whitespace;
        }
        let content = self.content_bounds_for_size(bounds.size);
        vec![
            AccessibilityNode::new(AccessibilityRole::TextRun)
                .value(text)
                .bounds(Rect::new(
                    crate::layout::Point::new(
                        bounds.origin.x + content.origin.x,
                        bounds.origin.y + content.origin.y,
                    ),
                    content.size,
                ))
                .payload(RolePayload::TextRun {
                    character_lengths,
                    word_starts,
                }),
        ]
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        if self.disabled {
            return EventOutcome::ignored();
        }
        match request {
            // Whole-value replacement (dictation, AX scripting, UIA
            // ValuePattern): select-all + insert reuses the exact typing
            // pipeline — max_length and the input filter validate the
            // whole candidate, and `set_value` fires `on_change` once
            // (audit C-029).
            AccessibilityActionRequest::SetValue(text) => {
                if text.is_empty() {
                    self.clear_value();
                    return EventOutcome::redraw()
                        .with_invalidation(crate::component::EventInvalidation::ACCESSIBILITY);
                }
                let previous_caret = self.caret_index;
                let previous_anchor = self.selection_anchor;
                self.select_all();
                if self.insert_text_at_caret(text) {
                    EventOutcome::redraw()
                        .with_invalidation(crate::component::EventInvalidation::ACCESSIBILITY)
                } else {
                    // Rejected by the filter/cap: restore the caret state
                    // the select-all clobbered — a failed AT write must
                    // leave the field untouched.
                    self.caret_index = previous_caret;
                    self.selection_anchor = previous_anchor;
                    EventOutcome::ignored()
                }
            }
            // Selection-replacement/insert-at-caret semantics, same path
            // as a keystroke or paste.
            AccessibilityActionRequest::ReplaceSelectedText(text) => {
                if self.insert_text_at_caret(text) {
                    EventOutcome::redraw()
                        .with_invalidation(crate::component::EventInvalidation::ACCESSIBILITY)
                } else {
                    EventOutcome::ignored()
                }
            }
            _ => EventOutcome::ignored(),
        }
    }
}

impl Focusable for TextFieldElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.disabled {
            FocusBehavior::disabled()
        } else {
            FocusBehavior::focusable()
        }
    }

    fn accepts_text_input(&self) -> bool {
        // A disabled field cannot take focus (`focus_behavior` above), so
        // whenever this element is the focused target the OS IME should
        // be live for it.
        true
    }

    fn ime_cursor_area(&self, size: Size) -> Option<Rect> {
        self.caret_rect_in(size)
    }

    fn pending_focus_request(&self) -> Option<FocusRequest> {
        self.focused.peek_request()
    }

    fn take_pending_focus_request(&mut self) -> Option<FocusRequest> {
        // Atomic claim on the shared FocusState — `request_focus()` can
        // land from any thread, so the default peek+clear composition
        // (atomic only under exclusive `&mut` storage) is not enough
        // here (audit B9).
        self.focused.take_request()
    }

    fn focus_restore_policy(&self) -> FocusRestorePolicy {
        if self.restore_focus_when_enabled {
            FocusRestorePolicy::RestoreWhenFocusable
        } else {
            FocusRestorePolicy::Clear
        }
    }

    fn wants_outside_press_blur(&self) -> bool {
        self.focused.outside_press_blur_enabled()
    }
}

impl CommandProvider for TextFieldElement {
    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>) {
        if self.disabled {
            return;
        }

        commands.push(CommandBinding::new(
            Command::text_select_all(),
            Shortcut::logical(Key::Character('a'), Modifiers::primary_shortcut()),
        ));
        commands.push(CommandBinding::new(
            Command::text_select_all(),
            Shortcut::physical(
                PhysicalKey::Code(PhysicalKeyCode::KeyA),
                Modifiers::primary_shortcut(),
            ),
        ));

        // Paste is always available (even on secure fields). Copy/Cut are
        // suppressed on secure fields so a masked secret can't be lifted out.
        commands.push(CommandBinding::new(
            Command::text_paste(),
            Shortcut::logical(Key::Character('v'), Modifiers::primary_shortcut()),
        ));
        commands.push(CommandBinding::new(
            Command::text_paste(),
            Shortcut::physical(
                PhysicalKey::Code(PhysicalKeyCode::KeyV),
                Modifiers::primary_shortcut(),
            ),
        ));
        if !self.secure {
            for (ch, code, command) in [
                ('c', PhysicalKeyCode::KeyC, Command::text_copy()),
                ('x', PhysicalKeyCode::KeyX, Command::text_cut()),
            ] {
                commands.push(CommandBinding::new(
                    command.clone(),
                    Shortcut::logical(Key::Character(ch), Modifiers::primary_shortcut()),
                ));
                commands.push(CommandBinding::new(
                    command,
                    Shortcut::physical(PhysicalKey::Code(code), Modifiers::primary_shortcut()),
                ));
            }
        }
    }

    fn on_command(
        &mut self,
        command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if self.disabled || !self.is_focused() {
            return EventOutcome::ignored();
        }

        match command.id() {
            Command::TEXT_SELECT_ALL_ID => {
                if self.select_all() {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::handled()
                }
            }
            Command::TEXT_COPY_ID => self.copy_selection(),
            Command::TEXT_CUT_ID => self.cut_selection(),
            Command::TEXT_PASTE_ID => self.paste_from_clipboard(),
            _ => EventOutcome::ignored(),
        }
    }
}
