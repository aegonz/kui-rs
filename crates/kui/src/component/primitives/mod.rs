//! Primitive view components.
//!
//! These are the basic building blocks for UI - simple views that
//! render directly to primitives without children.

mod canvas;
mod circle;
mod empty;
mod graphic;
mod icon;
mod image;
mod line;
mod rect;
mod shader_fill;
pub mod striped_fill;
mod svg;
mod text;
mod text_field;
mod truncating_text;

pub use canvas::{CanvasElement, CanvasView};
pub use circle::{CircleElement, CircleView};
pub use empty::{Empty, EmptyElement};
pub use graphic::{GraphicElement, GraphicView};
pub use icon::{SymbolEffect, SymbolElement, SymbolView};
pub use image::{ImageElement, ImageView};
pub use line::{LineElement, LineView};
pub use rect::{RectElement, RectView};
pub use shader_fill::{ShaderFillElement, ShaderFillView};
pub use striped_fill::StripedFill;
pub use svg::{SvgElement, SvgView};
pub use text::{TextElement, TextView};
pub use text_field::{
    InputFilter, TextField, TextFieldElement, TextFieldEscapeBehavior, TextFieldStyle,
};
pub use truncating_text::{TruncatingText, TruncatingTextElement, truncating_text_with_tooltip};
