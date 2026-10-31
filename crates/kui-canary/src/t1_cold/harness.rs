//! One in-process harness per cold transition.
//!
//! A production window shapes text with a `TextMeasurer` over the same
//! `TextSystem` its renderer rasterizes from, with the app's default font
//! in the environment. [`ColdRig`] opens that pair before the measured
//! span; [`ColdRig::mount`] builds the container, and [`ColdHarness`] times
//! UI frames (`pump`: rebuild, layout, primitive emission) and renders
//! (`PixelRenderer` encode and submit; readback excluded).

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use kui::component::AnyView;
use kui::environment::Environment;
use kui::layout::Size;
use kui::metrics::counters::FramePath;
use kui::render::ShaderRegistry;
use kui::text::{DefaultFontFamily, TextMeasurer, TextSystem};
use kui_test::Harness;
use kui_test::pixels::PixelRenderer;

use super::{COLD_SCALE, ns};
use crate::scene::REPLICA_FONT_FAMILY;
use crate::scenes::rs01_charts_live::LOGICAL_SIZE;

/// The text system and the renderer, opened before the measured span.
pub struct ColdRig {
    environment: Environment,
    renderer: PixelRenderer,
}

impl ColdRig {
    /// Load the font database and build the renderer's pipelines.
    pub fn new() -> Self {
        let text_system = Arc::new(Mutex::new(TextSystem::new()));
        let renderer = PixelRenderer::with_shader_registry_and_text_system(
            &ShaderRegistry::new(),
            Arc::clone(&text_system),
        );
        let mut environment = Environment::new();
        environment.insert(TextMeasurer::from_shared(text_system));
        environment.insert(DefaultFontFamily::new(REPLICA_FONT_FAMILY));
        Self {
            environment,
            renderer,
        }
    }

    /// Build the container around `root` at the replica window's size; nothing is pumped.
    pub fn mount(self, root: impl FnOnce() -> Box<dyn AnyView> + Send + 'static) -> ColdHarness {
        let (width, height) = LOGICAL_SIZE;
        let mut harness = Harness::builder()
            .legacy_pump()
            .size(width, height)
            .scale_factor(COLD_SCALE)
            .record_dispatch(false)
            .environment(self.environment)
            .build(root);
        // Production windows start with the AccessKit latch off.
        harness
            .container_mut()
            .set_accessibility_activation(Arc::new(AtomicBool::new(false)));
        ColdHarness {
            harness,
            renderer: self.renderer,
            size: Size::new(width, height),
            #[cfg(test)]
            target_size: (0, 0),
        }
    }
}

impl Default for ColdRig {
    fn default() -> Self {
        Self::new()
    }
}

/// A mounted container and its renderer.
pub struct ColdHarness {
    harness: Harness,
    renderer: PixelRenderer,
    size: Size,
    /// The last render's target in physical pixels, which tests read to pin
    /// the scale a transition renders at.
    #[cfg(test)]
    target_size: (u32, u32),
}

impl ColdHarness {
    /// One UI frame, then one render at `scale`: `(ui_ns, render_ns)`.
    pub fn frame(&mut self, scale: f32) -> (u64, u64) {
        let started = Instant::now();
        {
            // A window runs this half on its UI thread.
            let _ui = FramePath::Ui.enter();
            self.harness.pump();
        }
        let ui_ns = ns(started);
        (ui_ns, self.render(scale))
    }

    /// Render the current recording at `scale`, without a UI frame.
    pub fn render(&mut self, scale: f32) -> u64 {
        // A window runs this half on its render thread.
        let _render = FramePath::Render.enter();
        let (primitives, _ids, slices) = self.harness.render_owned_recording();
        let (_image, timing) =
            self.renderer
                .render_to_image_with_timing(&primitives, &slices, self.size, scale);
        #[cfg(test)]
        {
            self.target_size = _image.dimensions();
        }
        u64::try_from(timing.gpu_submit.as_nanos()).unwrap_or(u64::MAX)
    }

    /// The last render's target in physical pixels; `(0, 0)` before the first.
    #[cfg(test)]
    pub(super) const fn target_size(&self) -> (u32, u32) {
        self.target_size
    }

    /// The container's environment.
    pub fn environment(&self) -> &Environment {
        self.harness.environment()
    }

    /// The harness, for structural assertions.
    pub fn harness_mut(&mut self) -> &mut Harness {
        &mut self.harness
    }
}

#[cfg(test)]
mod tests {
    use kui::TextView;
    use kui::metrics::counters::FontMatchScans;
    use kui::text::{DefaultFontFamily, TextMeasurer};

    use super::*;
    use crate::scene::REPLICA_FONT_FAMILY;

    #[test]
    fn the_container_measures_with_the_shared_text_system_and_the_replica_font() {
        let cold = ColdRig::new().mount(|| Box::new(TextView::new("cold")));
        let environment = cold.environment();
        let measurer = environment.get::<TextMeasurer>().expect("a measurer");
        assert!(
            Arc::ptr_eq(&measurer.shared(), &cold.renderer.text_system()),
            "layout shapes with the TextSystem the renderer rasterizes from"
        );
        assert_eq!(
            environment
                .get::<DefaultFontFamily>()
                .map(DefaultFontFamily::name),
            Some(REPLICA_FONT_FAMILY)
        );
    }

    #[test]
    fn a_frame_reports_ui_and_render_time() {
        let mut cold = ColdRig::new().mount(|| Box::new(TextView::new("cold")));
        let (ui_ns, render_ns) = cold.frame(COLD_SCALE);
        assert!(ui_ns > 0, "the first frame lays the text out");
        assert!(render_ns > 0, "the first frame encodes and submits");
        assert!(cold.render(1.0) > 0, "a render without a UI frame");
    }

    /// Both halves shape through one text system and the UI half shapes
    /// first, so a render matches a style only after a font load has
    /// cleared cosmic's match cache and the shaped-text cache. That
    /// render's scan shows the thread class the render half runs under.
    #[test]
    fn a_render_half_counts_its_scans_on_the_render_thread() {
        let mut cold = ColdRig::new().mount(|| Box::new(TextView::new("cold")));
        let _ = cold.frame(COLD_SCALE);
        let loaded = cold
            .renderer
            .text_system()
            .lock()
            .expect("the text lock")
            .load_font(kui_test::fonts::FONT_BYTES);
        assert!(loaded > 0, "a face loaded, so both caches cleared");
        let before = FontMatchScans::this_thread();
        let _ = cold.render(COLD_SCALE);
        assert_eq!(
            FontMatchScans::this_thread().since(before),
            FontMatchScans {
                ui_thread: 0,
                render_thread: 2,
                worker: 0,
            },
            "the render half reshapes its one string: the default style every buffer \
             matches first, then the string's"
        );
    }

    #[test]
    fn the_container_starts_with_the_accesskit_latch_off() {
        let mut cold = ColdRig::new().mount(|| Box::new(TextView::new("cold")));
        let _ = cold.frame(COLD_SCALE);
        assert_eq!(
            cold.harness_mut()
                .container_mut()
                .a11y_tree_build_invocations(),
            0,
            "no AccessKit tree is built while no assistive tech listens"
        );
    }
}
