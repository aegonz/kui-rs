//! TextField input and caret support helpers.

#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

use unicode_segmentation::UnicodeSegmentation;

use crate::component::context::BuildContext;
use crate::input::{Key, Modifiers, NamedKey, PhysicalKey, PhysicalKeyCode};
use crate::interaction::ElementId;
use crate::state::Binding;
use crate::style::TextStyle;

use crate::animation::Curve;

use super::{CARET_BLINK_FADE, CARET_BLINK_ON, CARET_BLINK_PERIOD};

pub(super) fn display_text(value: &str, secure: bool) -> String {
    if secure {
        "*".repeat(grapheme_count(value))
    } else {
        value.to_string()
    }
}

pub(super) fn grapheme_count(value: &str) -> usize {
    UnicodeSegmentation::graphemes(value, true).count()
}

pub(super) fn grapheme_count_up_to_byte(value: &str, byte_index: usize) -> usize {
    let clamped = byte_index.min(value.len());
    let boundary = if value.is_char_boundary(clamped) {
        clamped
    } else {
        value
            .char_indices()
            .map(|(index, _)| index)
            .take_while(|index| *index < clamped)
            .last()
            .unwrap_or(0)
    };

    grapheme_count(&value[..boundary])
}

pub(super) fn byte_index_for_grapheme(value: &str, grapheme_index: usize) -> usize {
    UnicodeSegmentation::grapheme_indices(value, true)
        .nth(grapheme_index)
        .map_or(value.len(), |(index, _)| index)
}

pub(super) fn caret_offsets_for_text(
    text: &str,
    style: &TextStyle,
    mut measure_width: impl FnMut(&str, &TextStyle) -> f32,
) -> Vec<f32> {
    let mut offsets = Vec::with_capacity(grapheme_count(text) + 1);
    offsets.push(0.0);
    for (index, _) in UnicodeSegmentation::grapheme_indices(text, true).skip(1) {
        offsets.push(measure_width(&text[..index], style));
    }
    if !text.is_empty() {
        offsets.push(measure_width(text, style));
    }
    offsets
}

pub(super) fn caret_index_for_x(offsets: &[f32], x: f32) -> usize {
    if offsets.len() <= 1 {
        return 0;
    }

    for index in 0..(offsets.len() - 1) {
        let midpoint = (offsets[index] + offsets[index + 1]) * 0.5;
        if x < midpoint {
            return index;
        }
    }

    offsets.len() - 1
}

/// Smoothly faded caret alpha in `[0, 1]` for the cycle that started at
/// `epoch`. The caret holds at full opacity for the visible portion of the
/// cycle, fades out with [`Curve::EaseInOut`] over `CARET_BLINK_FADE`, holds
/// at zero, and fades back in symmetrically. Replaces the previous boolean
/// square wave so the caret blink uses the framework's modern animation
/// curves instead of snapping on/off.
pub(super) fn caret_blink_alpha(epoch: Instant, now: Instant) -> f32 {
    let period_ms = CARET_BLINK_PERIOD.as_millis() as f32;
    let on_ms = CARET_BLINK_ON.as_millis() as f32;
    let fade_ms = CARET_BLINK_FADE.as_millis() as f32;
    let elapsed_ms = now.saturating_duration_since(epoch).as_millis() as f32;
    let cycle = elapsed_ms.rem_euclid(period_ms);

    let fade_out_start = (on_ms - fade_ms).max(0.0);
    let fade_in_start = (period_ms - fade_ms).max(on_ms);

    if cycle < fade_out_start {
        1.0
    } else if cycle < on_ms {
        let t = ((cycle - fade_out_start) / fade_ms.max(1e-3)).clamp(0.0, 1.0);
        #[allow(clippy::cast_possible_truncation)]
        let alpha = 1.0 - Curve::EaseInOut.sample(f64::from(t));
        alpha as f32
    } else if cycle < fade_in_start {
        0.0
    } else {
        let t = ((cycle - fade_in_start) / fade_ms.max(1e-3)).clamp(0.0, 1.0);
        #[allow(clippy::cast_possible_truncation)]
        let alpha = Curve::EaseInOut.sample(f64::from(t));
        alpha as f32
    }
}

#[cfg(test)]
pub(super) fn duration_until_next_caret_blink_transition(epoch: Instant, now: Instant) -> Duration {
    let elapsed_ms = now.saturating_duration_since(epoch).as_millis();
    let period_ms = CARET_BLINK_PERIOD.as_millis();
    let on_ms = CARET_BLINK_ON.as_millis();
    let cycle_ms = elapsed_ms % period_ms;
    let next_ms = if cycle_ms < on_ms {
        on_ms - cycle_ms
    } else {
        period_ms - cycle_ms
    };

    Duration::from_millis(next_ms as u64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextFieldKeyAction {
    SelectAll,
    Submit,
    Backspace,
    Delete,
    MoveLeft,
    MoveRight,
    Home,
    End,
    TextInput,
}

pub(super) fn text_field_key_action(
    key: &Key,
    physical_key: PhysicalKey,
    modifiers: &Modifiers,
) -> TextFieldKeyAction {
    if is_select_all_shortcut(key, physical_key, modifiers) {
        return TextFieldKeyAction::SelectAll;
    }

    match key {
        Key::Named(NamedKey::Enter) => TextFieldKeyAction::Submit,
        Key::Named(NamedKey::Backspace) => TextFieldKeyAction::Backspace,
        Key::Named(NamedKey::Delete) => TextFieldKeyAction::Delete,
        Key::Named(NamedKey::ArrowLeft) => TextFieldKeyAction::MoveLeft,
        Key::Named(NamedKey::ArrowRight) => TextFieldKeyAction::MoveRight,
        Key::Named(NamedKey::Home) => TextFieldKeyAction::Home,
        Key::Named(NamedKey::End) => TextFieldKeyAction::End,
        _ => physical_text_field_key_action(physical_key),
    }
}

fn physical_text_field_key_action(physical_key: PhysicalKey) -> TextFieldKeyAction {
    match physical_key {
        PhysicalKey::Code(PhysicalKeyCode::Enter) => TextFieldKeyAction::Submit,
        PhysicalKey::Code(PhysicalKeyCode::Backspace) => TextFieldKeyAction::Backspace,
        PhysicalKey::Code(PhysicalKeyCode::Delete) => TextFieldKeyAction::Delete,
        PhysicalKey::Code(PhysicalKeyCode::ArrowLeft) => TextFieldKeyAction::MoveLeft,
        PhysicalKey::Code(PhysicalKeyCode::ArrowRight) => TextFieldKeyAction::MoveRight,
        PhysicalKey::Code(PhysicalKeyCode::Home) => TextFieldKeyAction::Home,
        PhysicalKey::Code(PhysicalKeyCode::End) => TextFieldKeyAction::End,
        PhysicalKey::Code(_) | PhysicalKey::Unidentified => TextFieldKeyAction::TextInput,
    }
}

fn is_primary_shortcut_only(modifiers: &Modifiers) -> bool {
    if !modifiers.command_or_control() || modifiers.shift || modifiers.alt {
        return false;
    }

    #[cfg(target_os = "macos")]
    {
        !modifiers.control
    }

    #[cfg(not(target_os = "macos"))]
    {
        !modifiers.super_key
    }
}

fn is_select_all_shortcut(key: &Key, physical_key: PhysicalKey, modifiers: &Modifiers) -> bool {
    if !is_primary_shortcut_only(modifiers) {
        return false;
    }

    matches!(key, Key::Character(character) if character.eq_ignore_ascii_case(&'a'))
        || matches!(physical_key, PhysicalKey::Code(PhysicalKeyCode::KeyA))
}

pub(super) fn create_hover_binding(ctx: &BuildContext, element_id: ElementId) -> Binding<bool> {
    create_bool_binding(ctx, element_id, 1)
}

fn create_bool_binding(ctx: &BuildContext, element_id: ElementId, slot: u32) -> Binding<bool> {
    let storage = ctx
        .state_storage()
        .expect("TextField requires BuildContext::with_state_support");
    let state_ref = ctx.state_ref();
    let (signal, _) = crate::state::get_or_init_state(
        storage,
        element_id,
        crate::state::StateSlot::Positional(slot as usize),
        crate::state::OwnerInvalidation::Always,
        || false,
    );
    Binding::new(signal, state_ref)
}

/// Sanitize a string for insertion into a single-line field.
///
/// Newlines (`\n`, `\r`, `\r\n`) and Unicode line/paragraph separators (`U+2028`, `U+2029`) flatten to a single space; all other control characters (including horizontal tab) are stripped. The result is still validated against the field's
/// input filter and `max_length` by `insert_text_at_caret`, so a paste can
/// still be rejected as a unit.
pub(super) fn sanitize_for_single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push(' ');
            }
            '\n' | '\u{2028}' | '\u{2029}' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod sanitize_tests {
    use super::sanitize_for_single_line;

    #[test]
    fn flattens_newlines_to_spaces() {
        assert_eq!(sanitize_for_single_line("a\nb"), "a b");
        assert_eq!(sanitize_for_single_line("a\r\nb"), "a b");
        assert_eq!(sanitize_for_single_line("a\rb"), "a b");
        assert_eq!(sanitize_for_single_line("a\u{2028}b"), "a b");
        assert_eq!(sanitize_for_single_line("a\u{2029}b"), "a b");
    }

    #[test]
    fn strips_other_control_chars() {
        assert_eq!(sanitize_for_single_line("a\tb\u{0007}c"), "abc");
    }

    #[test]
    fn keeps_plain_text_unchanged() {
        assert_eq!(sanitize_for_single_line("hello world"), "hello world");
    }

    #[test]
    fn all_control_input_sanitizes_to_empty() {
        assert_eq!(sanitize_for_single_line("\u{0007}\u{0008}"), "");
    }
}
