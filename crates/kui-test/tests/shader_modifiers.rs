//! End-to-end tests for the `.shader_fill()` leaf view, the
//! `.shader_effect()` view modifier, and the closure-driven
//! `.shader_effect_dynamic()` variant.
//!
//! The pixel tests need the `pixels` feature. The frame-demand test for
//! `.shader_effect_dynamic()` runs headless.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use kui::VisualModifiers;
use kui::animation::{
    Animation, AnimationChannel, AnimationController, AnimationPolicy, AnimationSpec,
    AnimationStatus, ListenerHandle,
};
use kui::component::AnyElement;
use kui::component::primitives::RectView;
#[cfg(feature = "pixels")]
use kui::component::primitives::ShaderFillView;
use kui::composites::{DynamicShaderEffectElement, UniformContext};
use kui::frame::{Activity, Lane};
use kui::interaction::ElementId;
use kui::render::{ShaderSchema, ShaderSource, ShaderUniforms, UniformField, UniformKind};
use kui::style::Color;
use kui_test::Harness;

/// Paint-flavor shader returning a uniform colour. Used by the
/// `.shader_fill()` test.
#[cfg(feature = "pixels")]
const COLOR_PAINT_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_paint(in: VertexOutput) -> @location(0) vec4<f32> {
    return user.color;
}
";

/// Effect-flavor shader that multiplies the sampled subtree by a `tint`
/// uniform. Used by the `.shader_effect()` test.
const TINT_EFFECT_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_effect(in: VertexOutput) -> @location(0) vec4<f32> {
    let s = textureSample(src_texture, src_sampler, in.uv);
    return s * user.tint;
}
";

#[cfg(feature = "pixels")]
fn color_schema() -> ShaderSchema {
    ShaderSchema::paint().with(UniformField::new("color", UniformKind::Vec4))
}

fn tint_schema() -> ShaderSchema {
    ShaderSchema::effect().with(UniformField::new("tint", UniformKind::Vec4))
}

#[test]
#[cfg(feature = "pixels")]
fn shader_fill_view_paints_the_registered_shader() {
    let mut builder = Harness::builder().size(48.0, 48.0);
    let id = builder.register_shader(
        "solid_color",
        ShaderSource::Wgsl(COLOR_PAINT_SHADER),
        color_schema(),
    );
    let layout = Arc::clone(&builder.shader_registry().lookup(id).layout);
    let mut h = builder.build(move || {
        let mut uniforms = ShaderUniforms::new(Arc::clone(&layout));
        uniforms.set_vec4("color", [1.0, 0.0, 0.0, 1.0]);
        Box::new(ShaderFillView::new(id, uniforms))
    });
    h.pump_until_idle();

    let img = h.render_to_image();
    let centre = img.get_pixel(24, 24);
    assert!(
        centre[3] > 0,
        "shader_fill centre pixel should be opaque, got {centre:?}"
    );
    assert!(
        centre[0] > 200 && centre[1] < 30 && centre[2] < 30,
        "shader_fill centre should be red, got {centre:?}",
    );
}

#[test]
#[cfg(feature = "pixels")]
fn shader_effect_modifier_runs_shader_over_subtree() {
    let mut builder = Harness::builder().size(48.0, 48.0);
    let id = builder.register_shader(
        "tint",
        ShaderSource::Wgsl(TINT_EFFECT_SHADER),
        tint_schema(),
    );
    let layout = Arc::clone(&builder.shader_registry().lookup(id).layout);
    let mut h = builder.build(move || {
        let mut uniforms = ShaderUniforms::new(Arc::clone(&layout));
        // Multiply white by [0, 1, 0, 1] → green pixels.
        uniforms.set_vec4("tint", [0.0, 1.0, 0.0, 1.0]);
        Box::new(RectView::filled(Color::WHITE).shader_effect(id, uniforms))
    });
    h.pump_until_idle();

    let img = h.render_to_image();
    let centre = img.get_pixel(24, 24);
    assert!(
        centre[1] > 200 && centre[0] < 30 && centre[2] < 30,
        "shader_effect centre should be green after tinting white, got {centre:?}",
    );
}

#[test]
#[cfg(feature = "pixels")]
fn shader_effect_dynamic_runs_closure_each_render_with_layout_size() {
    let mut builder = Harness::builder().size(48.0, 48.0);
    let id = builder.register_shader(
        "tint",
        ShaderSource::Wgsl(TINT_EFFECT_SHADER),
        tint_schema(),
    );
    let layout = Arc::clone(&builder.shader_registry().lookup(id).layout);

    // The closure pulls its tint from a Mutex the test driver controls,
    // and records the layout size it sees so we can confirm the
    // element threads `ctx.size()` through correctly. The driver flips
    // the tint between renders to prove the closure re-runs.
    let tint_slot: Arc<Mutex<[f32; 4]>> = Arc::new(Mutex::new([0.0, 1.0, 0.0, 1.0]));
    let observed_size: Arc<Mutex<(f32, f32)>> = Arc::new(Mutex::new((0.0, 0.0)));
    let tint_for_view = Arc::clone(&tint_slot);
    let size_for_view = Arc::clone(&observed_size);

    let mut h = builder.build(move || {
        let layout = Arc::clone(&layout);
        let tint_for_view = Arc::clone(&tint_for_view);
        let size_for_view = Arc::clone(&size_for_view);
        Box::new(
            RectView::filled(Color::WHITE).shader_effect_dynamic(id, move |_reg| {
                let layout = Arc::clone(&layout);
                let tint_for_view = Arc::clone(&tint_for_view);
                let size_for_view = Arc::clone(&size_for_view);
                move |ctx: &kui::composites::UniformContext<'_>| {
                    let size = ctx.size();
                    *size_for_view.lock().unwrap() = (size.width, size.height);
                    let mut u = ShaderUniforms::new(Arc::clone(&layout));
                    u.set_vec4("tint", *tint_for_view.lock().unwrap());
                    u
                }
            }),
        )
    });
    h.pump_until_idle();

    // First render: tint = (0,1,0,1) ⇒ centre pixel green.
    let img1 = h.render_to_image();
    let centre1 = *img1.get_pixel(24, 24);
    assert!(
        centre1[1] > 200 && centre1[0] < 30 && centre1[2] < 30,
        "first render centre should be green, got {centre1:?}",
    );

    // Closure must have observed the harness's 48×48 layout size.
    let (w, h_obs) = *observed_size.lock().unwrap();
    assert!(
        (w - 48.0).abs() < 0.5 && (h_obs - 48.0).abs() < 0.5,
        "closure should see layout size 48×48, got {w}×{h_obs}",
    );

    // Swap the tint to red, force a repaint by resizing (which marks
    // the tree layout-dirty), and verify the new render reflects the
    // updated uniforms — proving the closure re-ran.
    *tint_slot.lock().unwrap() = [1.0, 0.0, 0.0, 1.0];
    h.resize(48.0, 48.0);
    h.pump_until_idle();
    let _ = h.render_to_image();
    h.resize(64.0, 48.0);
    h.pump_until_idle();

    let img2 = h.render_to_image();
    let centre2 = *img2.get_pixel(32, 24);
    assert!(
        centre2[0] > 200 && centre2[1] < 30 && centre2[2] < 30,
        "second render centre should be red after tint swap, got {centre2:?}",
    );
}

/// An `Animation<f64>` the view takes before the harness exists, which
/// delegates to a controller on the harness's own binding once the test
/// sets it. `DynamicShaderEffect` takes its animations while the view is
/// built (inside `HarnessBuilder::build`) and subscribes to them when the
/// element mounts (the first frame); the test sets the controller between
/// the two.
struct LateAnimation(OnceLock<Arc<dyn Animation<f64>>>);

impl LateAnimation {
    fn inner(&self) -> &Arc<dyn Animation<f64>> {
        self.0
            .get()
            .expect("the test sets the animation before the first frame")
    }
}

impl Animation<f64> for LateAnimation {
    fn value(&self) -> f64 {
        self.inner().value()
    }

    fn status(&self) -> AnimationStatus {
        self.inner().status()
    }

    fn add_listener_boxed(&self, listener: Box<dyn Fn() + Send + Sync>) -> ListenerHandle {
        self.inner().add_listener_boxed(listener)
    }

    fn add_status_listener_boxed(
        &self,
        listener: Box<dyn Fn(AnimationStatus) + Send + Sync>,
    ) -> ListenerHandle {
        self.inner().add_status_listener_boxed(listener)
    }
}

/// What an animation tick left on the effect, read right after the effect's
/// own listener ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct TickMarks {
    /// Waiting in the Paint lane.
    paint: bool,
    /// Rebuild-dirty.
    rebuild: bool,
    /// Attributed relayout work.
    layout: bool,
}

/// ADR-046 decision 24: the effect reads its uniforms at render, so an
/// animation tick marks the node on the Paint lane. The tick's frame runs
/// the uniforms closure with the new value and never rebuilds the element.
/// On the frame loop the tick, its marks and the frame are one step: the
/// test reads the marks from a listener that runs right after the effect's,
/// and asserts on the frame.
#[test]
fn shader_effect_dynamic_animation_tick_repaints_without_rebuild() {
    let late = Arc::new(LateAnimation(OnceLock::new()));
    let animation: Arc<dyn Animation<f64>> = late.clone();

    let mut builder = Harness::builder().size(48.0, 48.0);
    let id = builder.register_shader(
        "tint",
        ShaderSource::Wgsl(TINT_EFFECT_SHADER),
        tint_schema(),
    );
    let layout = Arc::clone(&builder.shader_registry().lookup(id).layout);
    let sampled: Arc<Mutex<Vec<f64>>> = Arc::default();
    let sampled_by_view = Arc::clone(&sampled);
    let mut h = builder.build(move || {
        Box::new(
            RectView::filled(Color::WHITE).shader_effect_dynamic(id, move |reg| {
                let level = reg.add_animation(animation);
                move |ctx: &UniformContext<'_>| {
                    let value = ctx.animation_value(level);
                    sampled_by_view.lock().unwrap().push(value);
                    let v = ctx.float(level);
                    let mut u = ShaderUniforms::new(Arc::clone(&layout));
                    u.set_vec4("tint", [v, v, v, 1.0]);
                    u
                }
            }),
        )
    });
    // The harness's binding exists now: the frame loop fires the controller
    // like any registration.
    let controller = AnimationController::new(h.scheduler(), Lane::Paint, Activity::Essential);
    assert!(
        late.0.set(controller.animation()).is_ok(),
        "the animation is set once"
    );
    h.pump_until_idle();
    let effect = dynamic_shader_effect_id(&mut h);
    let renders_before = sampled.lock().unwrap().len();
    assert!(renders_before > 0, "the effect renders on its first frame");

    let spec = AnimationSpec::linear(Duration::from_millis(100))
        .resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
        .expect("normal motion resolves");
    let rebuilt = h.observe_dirty();
    let relayouts = h.full_relayout_passes();
    // The effect subscribed when it mounted, and a controller notifies in
    // subscription order, so this listener runs right after the effect
    // marks itself, inside the frame step's firing and before its frame.
    let registry = h.dirty_registry();
    let marks: Arc<Mutex<Vec<TickMarks>>> = Arc::default();
    let marks_by_tick = Arc::clone(&marks);
    let _probe = controller.animation().add_listener_boxed(Box::new(move || {
        marks_by_tick.lock().unwrap().push(TickMarks {
            paint: registry.is_paint_only(effect),
            rebuild: registry.is_dirty(effect),
            layout: registry.is_layout_changed(effect),
        });
    }));
    let _run = controller.animate_to(1.0, spec);
    // The first firing anchors the run at zero elapsed; the next slot's
    // advances it (8.333 ms of 100 ms).
    let ticked = (0..4)
        .find_map(|_| {
            h.pump();
            let value = controller.value();
            (value > 0.0).then_some(value)
        })
        .unwrap_or_else(|| controller.value());
    assert!(
        ticked > 0.0 && ticked < 1.0,
        "the tick advances the run: {ticked}"
    );

    let marks = marks.lock().unwrap().clone();
    assert!(!marks.is_empty(), "the tick notifies the effect");
    let paint_only = TickMarks {
        paint: true,
        rebuild: false,
        layout: false,
    };
    assert!(
        marks.iter().all(|&tick| tick == paint_only),
        "an animation tick must mark the effect on the Paint lane only: {marks:?}",
    );

    let fired = h.last_fired_lanes();
    assert!(
        fired.contains(Lane::Paint),
        "the tick's frame fired the controller's Paint lane: {fired:?}",
    );
    assert!(
        !fired.contains(Lane::Layout) && !fired.contains(Lane::Rebuild),
        "an animation tick must ask for no layout or rebuild: {fired:?}",
    );
    assert!(
        rebuilt.is_clean(),
        "the tick's frames must rebuild nothing, rebuilt {:?}",
        rebuilt.newly_dirty(),
    );
    assert_eq!(
        h.full_relayout_passes(),
        relayouts,
        "an animation tick must not relayout the tree",
    );
    assert!(
        !h.is_paint_dirty(effect),
        "the tick's frame consumed the effect's Paint mark",
    );
    let sampled = sampled.lock().unwrap();
    assert!(
        sampled.len() > renders_before,
        "the tick's frame must re-run the uniforms closure",
    );
    assert_eq!(
        sampled.last().copied(),
        Some(ticked),
        "the closure must sample the ticked value",
    );
}

/// The id of the one mounted `DynamicShaderEffect` element.
fn dynamic_shader_effect_id(h: &mut Harness) -> ElementId {
    fn find(element: &dyn AnyElement) -> Option<ElementId> {
        if element.as_any().is::<DynamicShaderEffectElement>() {
            return Some(element.element_id());
        }
        element
            .children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }
    let root = h
        .container_mut()
        .reconciler_mut()
        .root()
        .expect("the harness mounts a root");
    find(root).expect("a DynamicShaderEffect is mounted")
}
