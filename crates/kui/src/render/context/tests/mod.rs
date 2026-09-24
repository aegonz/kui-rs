//! Test submodules for `RenderContext`.
//!
//! Split from a 1,238-LOC single `tests.rs`. Tests are clustered by
//! primitive emitter / capability (rect, line, text, path, transform,
//! clip, group effects, lifecycle, box style, state). No test was
//! modified or removed.

mod box_style;
mod clip;
mod group_effects;
mod lifecycle;
mod line_emit;
mod path_emit;
mod rect_emit;
mod state;
mod text_emit;
mod transform;
