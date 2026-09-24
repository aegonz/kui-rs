//! Visual fixture for inspecting SVG/icon path crispness across display scales.
//!
//! Run with:
//! ```bash
//! cargo run --example vector_crispness
//! ```

use std::sync::{Arc, OnceLock};

use kui::{
    App, Color, HStack, LayoutModifiers, RectView, Spacer, Stroke, SvgDocument, SvgView,
    SymbolDocument, SymbolView, TextView, VStack, WindowInstancePolicy, WindowOpenRequest,
    WindowOptions, ZStack,
};

const BOOTSTRAP_EYE_FILL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" class="bi bi-eye-fill" viewBox="0 0 16 16">
  <path d="M10.5 8a2.5 2.5 0 1 1-5 0 2.5 2.5 0 0 1 5 0"/>
  <path d="M0 8s3-5.5 8-5.5S16 8 16 8s-3 5.5-8 5.5S0 8 0 8m8 3.5a3.5 3.5 0 1 0 0-7 3.5 3.5 0 0 0 0 7"/>
</svg>"#;

const BOOTSTRAP_EYE_SLASH_FILL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" class="bi bi-eye-slash-fill" viewBox="0 0 16 16">
  <path d="m10.79 12.912-1.614-1.615a3.5 3.5 0 0 1-4.474-4.474l-2.06-2.06C.938 6.278 0 8 0 8s3 5.5 8 5.5a7 7 0 0 0 2.79-.588M5.21 3.088A7 7 0 0 1 8 2.5c5 0 8 5.5 8 5.5s-.939 1.721-2.641 3.238l-2.062-2.062a3.5 3.5 0 0 0-4.474-4.474z"/>
  <path d="M5.525 7.646a2.5 2.5 0 0 0 2.829 2.829zm4.95.708-2.829-2.83a2.5 2.5 0 0 1 2.829 2.829zm3.171 6-12-12 .708-.708 12 12z"/>
</svg>"#;

const BOOTSTRAP_INFO_CIRCLE_FILL_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" fill="currentColor" class="bi bi-info-circle-fill" viewBox="0 0 16 16">
  <path d="M8 16A8 8 0 1 0 8 0a8 8 0 0 0 0 16m.93-9.412-1 4.705c-.07.34.029.533.304.533.194 0 .487-.07.686-.246l-.088.416c-.287.346-.92.598-1.465.598-.703 0-1.002-.422-.808-1.319l.738-3.468c.064-.293.006-.399-.287-.47l-.451-.081.082-.381 2.29-.287zM8 5.5a1 1 0 1 1 0-2 1 1 0 0 1 0 2"/>
</svg>"#;

const CURVED_FILL_AND_STROKE_SVG: &str = r##"<svg width="24" height="24" viewBox="0 0 24 24">
  <path d="M3 19 C5 5 19 5 21 19 C16 15 8 15 3 19 Z" fill="#111"/>
  <path d="M4 12 C8 4 16 4 20 12" fill="none" stroke="#111" stroke-width="1.5" stroke-linecap="round"/>
</svg>"##;

fn main() {
    App::new()
        .window_scene(
            "vector-crispness",
            WindowInstancePolicy::Singleton,
            |_session| {
                ZStack::new((
                    RectView::new().fill(Color::rgb(0x18, 0x1a, 0x20)),
                    VStack::new((
                        TextView::new("Vector Crispness")
                            .font_size(20.0)
                            .color(Color::WHITE),
                        Spacer::min(20.0),
                        HStack::new((
                            SymbolView::new(eye_icon())
                                .size(96.0, 96.0)
                                .tint(Color::WHITE),
                            Spacer::min(28.0),
                            SymbolView::new(eye_slash_icon())
                                .size(96.0, 96.0)
                                .tint(Color::WHITE),
                            Spacer::min(28.0),
                            SvgView::new(curved_svg())
                                .size(96.0, 96.0)
                                .tint(Color::WHITE),
                        ))
                        .spacing(0.0),
                        Spacer::min(24.0),
                        HStack::new((
                            SymbolView::new(eye_icon())
                                .size(24.0, 24.0)
                                .tint(Color::rgb(0x89, 0xb4, 0xfa)),
                            Spacer::min(16.0),
                            SymbolView::new(eye_slash_icon())
                                .size(24.0, 24.0)
                                .tint(Color::rgb(0xf5, 0xc2, 0xe7)),
                            Spacer::min(16.0),
                            SvgView::new(curved_svg())
                                .size(24.0, 24.0)
                                .tint(Color::rgb(0xa6, 0xe3, 0xa1)),
                        ))
                        .spacing(0.0),
                        Spacer::min(20.0),
                        HStack::new((
                            TextView::new("14px")
                                .font_size(14.0)
                                .color(Color::rgba(255, 255, 255, 185)),
                            Spacer::min(14.0),
                            SymbolView::new(info_icon())
                                .size(14.0, 14.0)
                                .tint(Color::WHITE),
                            Spacer::min(16.0),
                            SymbolView::new(eye_icon())
                                .size(14.0, 14.0)
                                .tint(Color::rgb(0x89, 0xb4, 0xfa)),
                            Spacer::min(16.0),
                            SymbolView::new(eye_slash_icon())
                                .size(14.0, 14.0)
                                .tint(Color::rgb(0xf5, 0xc2, 0xe7)),
                        ))
                        .spacing(0.0),
                    ))
                    .spacing(0.0)
                    .padding(32.0),
                    RectView::new()
                        .stroke(Stroke::new(Color::rgba(255, 255, 255, 32), 1.0))
                        .corner_radius(8.0)
                        .padding(12.0),
                ))
            },
        )
        .open_initial_window(WindowOpenRequest::new(
            "vector-crispness",
            WindowOptions::new("Vector Crispness").size(520, 360),
        ))
        .run();
}

fn eye_icon() -> Arc<SymbolDocument> {
    static ICON: OnceLock<Arc<SymbolDocument>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(
            SymbolDocument::from_svg(BOOTSTRAP_EYE_FILL_SVG)
                .expect("Bootstrap eye-fill fixture should parse"),
        )
    }))
}

fn eye_slash_icon() -> Arc<SymbolDocument> {
    static ICON: OnceLock<Arc<SymbolDocument>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(
            SymbolDocument::from_svg(BOOTSTRAP_EYE_SLASH_FILL_SVG)
                .expect("Bootstrap eye-slash-fill fixture should parse"),
        )
    }))
}

fn info_icon() -> Arc<SymbolDocument> {
    static ICON: OnceLock<Arc<SymbolDocument>> = OnceLock::new();
    Arc::clone(ICON.get_or_init(|| {
        Arc::new(
            SymbolDocument::from_svg(BOOTSTRAP_INFO_CIRCLE_FILL_SVG)
                .expect("Bootstrap info-circle-fill fixture should parse"),
        )
    }))
}

fn curved_svg() -> Arc<SvgDocument> {
    static SVG: OnceLock<Arc<SvgDocument>> = OnceLock::new();
    Arc::clone(SVG.get_or_init(|| {
        Arc::new(
            SvgDocument::from_str(CURVED_FILL_AND_STROKE_SVG)
                .expect("curved vector fixture should parse"),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_icons_parse() {
        assert!(SymbolDocument::from_svg(BOOTSTRAP_EYE_FILL_SVG).is_ok());
        assert!(SymbolDocument::from_svg(BOOTSTRAP_EYE_SLASH_FILL_SVG).is_ok());
        assert!(SymbolDocument::from_svg(BOOTSTRAP_INFO_CIRCLE_FILL_SVG).is_ok());
        assert!(SvgDocument::from_str(CURVED_FILL_AND_STROKE_SVG).is_ok());
    }
}
