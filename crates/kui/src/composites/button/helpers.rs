//! Free helpers shared between the button view, element, and tests.

use crate::environment::{ControlContentStyle, Environment};
use crate::icon::SymbolPalette;
use crate::layout::Align2;

use super::ButtonStyle;

pub(super) fn button_content_style(style: &ButtonStyle) -> ControlContentStyle {
    ControlContentStyle::new(style.text_color, style.font_size)
        .disabled_opacity(0.5)
        .icon_palette(SymbolPalette::monochrome(style.text_color))
        .text_align(Align2::CENTER_CENTER)
}

pub(super) fn control_content_environment(
    parent: &Environment,
    style: ControlContentStyle,
) -> Environment {
    let mut env = parent.child();
    env.insert(style);
    env
}
