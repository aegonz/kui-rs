//! Circle view for drawing circles and ellipses.

use std::sync::Arc;

use crate::animation::{AnimatedField, AnimationChannel, Transaction};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, Lifecycle, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Size};
use crate::lifecycle::LifecycleContext;
use crate::reactive::DirtyRegistry;
use crate::render::RenderContext;
use crate::scheduler::SchedulerBinding;
use crate::style::{Color, Stroke};

/// A circle or ellipse view.
///
/// By default, creates a circle that fits within the available space.
/// Use `fixed_radius` to set a specific size.
///
/// # Example
///
/// ```ignore
/// CircleView::new()
///     .fill(Color::RED)
///     .radius(50.0)
///
/// CircleView::ellipse(30.0, 20.0)
///     .fill(Color::BLUE)
/// ```
#[derive(Debug, Clone)]
pub struct CircleView {
    /// Fill color (None = transparent).
    pub fill: Option<Color>,
    /// Stroke style (None = no stroke).
    pub stroke: Option<Stroke>,
    /// Fixed radius (None = fill available space as circle).
    pub fixed_radius: Option<f32>,
    /// Ellipse radii (if different from each other).
    pub ellipse_radii: Option<(f32, f32)>,
}

impl CircleView {
    /// Create a new circle view that fills available space.
    #[inline]
    pub fn new() -> Self {
        Self {
            fill: None,
            stroke: None,
            fixed_radius: None,
            ellipse_radii: None,
        }
    }

    /// Create a filled circle.
    #[inline]
    pub fn filled(color: Color) -> Self {
        Self {
            fill: Some(color),
            stroke: None,
            fixed_radius: None,
            ellipse_radii: None,
        }
    }

    /// Create an ellipse with specific radii.
    #[inline]
    pub fn ellipse(radius_x: f32, radius_y: f32) -> Self {
        Self {
            fill: None,
            stroke: None,
            fixed_radius: None,
            ellipse_radii: Some((radius_x, radius_y)),
        }
    }

    /// Set the fill color.
    #[inline]
    pub fn fill(mut self, color: Color) -> Self {
        self.fill = Some(color);
        self
    }

    /// Set the stroke.
    #[inline]
    pub fn stroke(mut self, stroke: Stroke) -> Self {
        self.stroke = Some(stroke);
        self
    }

    /// Set a fixed radius (creates a circle).
    #[inline]
    pub fn radius(mut self, radius: f32) -> Self {
        self.fixed_radius = Some(radius);
        self.ellipse_radii = None;
        self
    }

    /// Set ellipse radii.
    #[inline]
    pub fn radii(mut self, radius_x: f32, radius_y: f32) -> Self {
        self.ellipse_radii = Some((radius_x, radius_y));
        self.fixed_radius = None;
        self
    }
}

impl Default for CircleView {
    fn default() -> Self {
        Self::new()
    }
}

impl View for CircleView {
    type Element = CircleElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        CircleElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            fill: self.fill,
            animated_fill: self.fill.map(AnimatedField::new),
            stroke: self.stroke,
            animated_stroke_color: self.stroke.map(|stroke| AnimatedField::new(stroke.color)),
            fixed_radius: self.fixed_radius,
            ellipse_radii: self.ellipse_radii,
            scheduler: None,
            dirty_registry: None,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let changed = element.fill != self.fill
            || element.stroke != self.stroke
            || element.fixed_radius != self.fixed_radius
            || element.ellipse_radii != self.ellipse_radii;

        let tx = ctx.transaction();
        update_color_field(
            &mut element.animated_fill,
            element.fill,
            self.fill,
            &tx,
            element.scheduler.as_ref(),
            element.dirty_registry.as_ref(),
            element.id,
        );
        update_color_field(
            &mut element.animated_stroke_color,
            element.stroke.map(|stroke| stroke.color),
            self.stroke.map(|stroke| stroke.color),
            &tx,
            element.scheduler.as_ref(),
            element.dirty_registry.as_ref(),
            element.id,
        );
        element.fill = self.fill;
        element.stroke = self.stroke;
        element.fixed_radius = self.fixed_radius;
        element.ellipse_radii = self.ellipse_radii;

        // Clear dirty flag after rebuild
        element.dirty.clear_rebuild();

        changed
    }
}

/// Element backing for [`CircleView`].
pub struct CircleElement {
    id: ElementId,
    dirty: DirtyFlags,
    fill: Option<Color>,
    animated_fill: Option<AnimatedField<Color>>,
    stroke: Option<Stroke>,
    animated_stroke_color: Option<AnimatedField<Color>>,
    fixed_radius: Option<f32>,
    ellipse_radii: Option<(f32, f32)>,
    /// Cached at [`Self::on_mount`] so `rebuild` can attach a colour
    /// field's controller when the field's first animated change arrives.
    scheduler: Option<Arc<SchedulerBinding>>,
    dirty_registry: Option<Arc<DirtyRegistry>>,
}

impl Element for CircleElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        if let Some((rx, ry)) = self.ellipse_radii {
            // Ellipse with fixed radii — intrinsic-sized; clamp into the box.
            constraints.constrain(Size::new(rx * 2.0, ry * 2.0))
        } else if let Some(r) = self.fixed_radius {
            // Circle with fixed radius — intrinsic-sized; clamp into the box.
            let diameter = r * 2.0;
            constraints.constrain(Size::new(diameter, diameter))
        } else {
            // Fill available space as a circle (use minimum bounded dimension,
            // zero on unbounded axes — matching the old `to_finite(0, 0)`).
            let available = Size::new(
                if constraints.has_bounded_width() {
                    constraints.max.width
                } else {
                    0.0
                },
                if constraints.has_bounded_height() {
                    constraints.max.height
                } else {
                    0.0
                },
            );
            let diameter = available.width.min(available.height);
            // layout-v2: a circle is square by construction — it cannot honor a
            // tight, non-square `Exact(100, 200)` box. Clamp the diameter to the
            // bounded maxima only; raising it to a tight `min` (what
            // `constraints.constrain` would do) would un-square it back to the
            // taller axis. The owner's invariant is satisfied because parents
            // that want a specific box must propose a square/loose constraint.
            let diameter = diameter
                .min(constraints.max.width)
                .min(constraints.max.height);
            Size::new(diameter, diameter)
        }
    }

    fn max_intrinsic_width(&self, _height: f32) -> f32 {
        if let Some((rx, _)) = self.ellipse_radii {
            rx * 2.0
        } else if let Some(r) = self.fixed_radius {
            r * 2.0
        } else {
            0.0
        }
    }

    fn max_intrinsic_height(&self, _width: f32) -> f32 {
        if let Some((_, ry)) = self.ellipse_radii {
            ry * 2.0
        } else if let Some(r) = self.fixed_radius {
            r * 2.0
        } else {
            0.0
        }
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }

        // Center in local coordinates
        let center = Point::new(size.width / 2.0, size.height / 2.0);

        let (radius_x, radius_y) = if let Some((rx, ry)) = self.ellipse_radii {
            (rx.min(size.width / 2.0), ry.min(size.height / 2.0))
        } else if let Some(r) = self.fixed_radius {
            let r = r.min(size.width / 2.0).min(size.height / 2.0);
            (r, r)
        } else {
            let r = size.width.min(size.height) / 2.0;
            (r, r)
        };

        if (radius_x - radius_y).abs() < f32::EPSILON {
            // Circle
            if let Some(fill) = self.render_fill() {
                ctx.fill_circle(center, radius_x, fill);
            }
            if let Some(stroke) = self.render_stroke() {
                ctx.stroke_circle(center, radius_x, stroke);
            }
        } else {
            // Ellipse
            if let Some(fill) = self.render_fill() {
                ctx.fill_ellipse(center, radius_x, radius_y, fill);
            }
            // Note: stroke_ellipse would need to be added to RenderContext
            // For now, we skip ellipse stroke
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl CircleElement {
    fn render_fill(&self) -> Option<Color> {
        self.animated_fill
            .as_ref()
            .map(AnimatedField::value)
            .or(self.fill)
    }

    fn render_stroke(&self) -> Option<Stroke> {
        self.stroke.map(|stroke| Stroke {
            color: self
                .animated_stroke_color
                .as_ref()
                .map(AnimatedField::value)
                .unwrap_or(stroke.color),
            ..stroke
        })
    }
}

fn update_color_field(
    field: &mut Option<AnimatedField<Color>>,
    old: Option<Color>,
    new: Option<Color>,
    transaction: &Transaction,
    scheduler: Option<&Arc<SchedulerBinding>>,
    registry: Option<&Arc<DirtyRegistry>>,
    id: ElementId,
) {
    match (field.as_mut(), old, new) {
        (Some(field), Some(_), Some(new)) => {
            field.set_target_attaching(
                new,
                transaction.effective_animation(AnimationChannel::Color),
                scheduler,
                registry.map(|registry| (registry, id)),
                crate::frame::Lane::Paint,
                crate::frame::Activity::Essential,
            );
        }
        (_, _, Some(new)) => {
            // An element holds its scheduler from its mount to its unmount.
            *field = Some(AnimatedField::new(new).owner_mounted(scheduler.is_some()));
        }
        _ => {
            *field = None;
        }
    }
}

impl Lifecycle for CircleElement {
    fn on_mount(&mut self, ctx: &mut crate::lifecycle::MountContext) {
        if let Some(field) = self.animated_fill.as_mut() {
            field.attach_if_pending(
                ctx,
                crate::frame::Lane::Paint,
                crate::frame::Activity::Essential,
            );
        }
        if let Some(field) = self.animated_stroke_color.as_mut() {
            field.attach_if_pending(
                ctx,
                crate::frame::Lane::Paint,
                crate::frame::Activity::Essential,
            );
        }
        self.scheduler = Some(Arc::clone(ctx.scheduler()));
        self.dirty_registry = ctx.dirty_registry().cloned();
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        if let Some(field) = self.animated_fill.as_mut() {
            field.detach();
        }
        if let Some(field) = self.animated_stroke_color.as_mut() {
            field.detach();
        }
        self.scheduler = None;
        self.dirty_registry = None;
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::{AnimationSpec, Transaction};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::lifecycle::MountContext;
    use std::time::Duration;

    fn test_element(
        fill: Option<Color>,
        stroke: Option<Stroke>,
        fixed_radius: Option<f32>,
        ellipse_radii: Option<(f32, f32)>,
    ) -> CircleElement {
        CircleElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            fill,
            animated_fill: fill.map(AnimatedField::new),
            stroke,
            animated_stroke_color: stroke.map(|stroke| AnimatedField::new(stroke.color)),
            fixed_radius,
            ellipse_radii,
            scheduler: None,
            dirty_registry: None,
        }
    }

    #[test]
    fn test_circle_view_new() {
        let view = CircleView::new();
        assert!(view.fill.is_none());
        assert!(view.stroke.is_none());
        assert!(view.fixed_radius.is_none());
        assert!(view.ellipse_radii.is_none());
    }

    #[test]
    fn test_circle_view_filled() {
        let view = CircleView::filled(Color::RED);
        assert_eq!(view.fill, Some(Color::RED));
    }

    /// A scheduler on a fixed clock, and the instant the clock starts at.
    fn fixed_clock_scheduler() -> (Arc<SchedulerBinding>, std::time::Instant) {
        use crate::animation::{AnimationClock, FakeAnimationClock};

        let t0 = std::time::Instant::now();
        let scheduler = SchedulerBinding::new(
            Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>,
            crate::app::wake::WakeSlot::new(),
        );
        (scheduler, t0)
    }

    fn mount(
        circle: &mut CircleElement,
        scheduler: &Arc<SchedulerBinding>,
        registry: &Arc<DirtyRegistry>,
    ) {
        let mut mount = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone())
            .with_dirty_registry(registry.clone());
        mount.set_current_element_id(Some(circle.id));
        Lifecycle::on_mount(circle, &mut mount);
    }

    fn fill_field(circle: &CircleElement) -> &AnimatedField<Color> {
        circle.animated_fill.as_ref().expect("a fill has a field")
    }

    fn stroke_field(circle: &CircleElement) -> &AnimatedField<Color> {
        circle
            .animated_stroke_color
            .as_ref()
            .expect("a stroke has a field")
    }

    fn attached_fields(circle: &CircleElement) -> usize {
        [&circle.animated_fill, &circle.animated_stroke_color]
            .into_iter()
            .flatten()
            .filter(|field| field.is_attached())
            .count()
    }

    #[tokio::test]
    async fn mounting_and_unmounting_painted_circles_allocates_and_frees_nothing() {
        use crate::alloc_counter::AllocSnapshot;

        const CIRCLES: usize = 16;
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let mut ctx = h.build_context(&env);
        let lifecycle = ctx.lifecycle_context();
        let mut measured = Vec::new();
        for (painted, view) in [
            ("filled", CircleView::filled(Color::RED)),
            (
                "filled and stroked",
                CircleView::filled(Color::RED).stroke(Stroke::new(Color::WHITE, 1.0)),
            ),
        ] {
            let mut circles: Vec<_> = (0..CIRCLES).map(|_| view.build(&mut ctx)).collect();
            let mut mount =
                MountContext::new(tokio::runtime::Handle::current(), h.scheduler.clone())
                    .with_dirty_registry(h.registry.clone());
            let before = AllocSnapshot::current_thread();
            for circle in &mut circles {
                mount.set_current_element_id(Some(circle.id));
                Lifecycle::on_mount(circle, &mut mount);
            }
            let mounted = AllocSnapshot::current_thread().delta_since(before);
            let controllers: usize = circles.iter().map(attached_fields).sum();

            let before = AllocSnapshot::current_thread();
            for circle in &mut circles {
                Lifecycle::on_unmount(circle, &lifecycle);
            }
            let unmounted = AllocSnapshot::current_thread().delta_since(before);
            eprintln!(
                "CircleView, {painted}: {} allocations and {} bytes to mount, {} frees to \
                 unmount, {controllers} controllers, for {CIRCLES} circles",
                mounted.allocs, mounted.alloc_bytes, unmounted.deallocs
            );
            measured.push((painted, mounted, unmounted, controllers));
        }
        for (painted, mounted, unmounted, controllers) in measured {
            assert_eq!(controllers, 0, "{painted}");
            assert_eq!(mounted.allocs, 0, "{painted}");
            assert_eq!((unmounted.allocs, unmounted.deallocs), (0, 0), "{painted}");
        }
        assert_eq!(h.scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn the_first_animated_fill_change_samples_like_an_eagerly_attached_field() {
        use crate::frame::{Activity, Lane};

        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut circle = CircleView::filled(Color::RED).build(&mut ctx);
        mount(&mut circle, &scheduler, &h.registry);
        assert!(!fill_field(&circle).is_attached());
        let mut eager = AnimatedField::new(Color::RED);
        eager.attach_explicit(&scheduler, None, Lane::Paint, Activity::Essential);

        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let resolved = ctx
            .transaction_ref()
            .effective_animation(AnimationChannel::Color);
        let created = AnimatedField::<Color>::test_controller_creations();
        CircleView::filled(Color::BLUE).rebuild(&mut circle, &mut ctx);
        eager.set_target(Color::BLUE, resolved.clone());
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            created + 1
        );
        assert_eq!(fill_field(&circle).value(), Color::RED);
        assert_eq!(scheduler.registration_stats().firing(), 2);
        assert_eq!(scheduler.registration_stats().layout, 0);
        for ms in [0, 10, 30, 50] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(fill_field(&circle).value(), eager.value(), "at {ms} ms");
        }
        assert_ne!(fill_field(&circle).value(), Color::RED);
        assert_ne!(fill_field(&circle).value(), Color::BLUE);
        assert!(h.registry.is_paint_only(circle.id));

        // A change in flight continues from the sampled colour.
        CircleView::filled(Color::GREEN).rebuild(&mut circle, &mut ctx);
        eager.set_target(Color::GREEN, resolved);
        for ms in [50, 60, 90, 150, 200] {
            scheduler.fire_at(t0 + Duration::from_millis(ms));
            assert_eq!(fill_field(&circle).value(), eager.value(), "at {ms} ms");
        }
        assert_eq!(fill_field(&circle).value(), Color::GREEN);
        assert!(!fill_field(&circle).is_animating());
        assert_eq!(scheduler.registration_stats().firing(), 0);

        // A field that came to rest animates again with the same controller.
        CircleView::filled(Color::RED).rebuild(&mut circle, &mut ctx);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            created + 1
        );
        assert_eq!(scheduler.registration_stats().firing(), 1);
        Lifecycle::on_unmount(&mut circle, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_fill_change_without_an_animation_builds_no_controller() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, _t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut circle = CircleView::filled(Color::RED).build(&mut ctx);
        mount(&mut circle, &scheduler, &h.registry);

        let created = AnimatedField::<Color>::test_controller_creations();
        assert!(CircleView::filled(Color::BLUE).rebuild(&mut circle, &mut ctx));
        assert_eq!(fill_field(&circle).value(), Color::BLUE);
        assert_eq!(attached_fields(&circle), 0);
        assert_eq!(AnimatedField::<Color>::test_controller_creations(), created);

        // Nor does an animated rebuild that leaves the colour alone.
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        assert!(!CircleView::filled(Color::BLUE).rebuild(&mut circle, &mut ctx));
        assert_eq!(attached_fields(&circle), 0);
        assert_eq!(AnimatedField::<Color>::test_controller_creations(), created);
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[tokio::test]
    async fn a_fill_that_appears_on_a_rebuild_is_settled_until_its_next_animated_change() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut circle = CircleView::new().build(&mut ctx);
        mount(&mut circle, &scheduler, &h.registry);
        assert!(circle.animated_fill.is_none());

        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        let created = AnimatedField::<Color>::test_controller_creations();
        CircleView::filled(Color::RED).rebuild(&mut circle, &mut ctx);
        assert_eq!(fill_field(&circle).value(), Color::RED);
        assert_eq!(attached_fields(&circle), 0);
        assert_eq!(AnimatedField::<Color>::test_controller_creations(), created);

        CircleView::filled(Color::BLUE).rebuild(&mut circle, &mut ctx);
        assert_eq!(
            AnimatedField::<Color>::test_controller_creations(),
            created + 1
        );
        assert_eq!(fill_field(&circle).value(), Color::RED);
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(50));
        assert_ne!(fill_field(&circle).value(), Color::RED);
        assert_ne!(fill_field(&circle).value(), Color::BLUE);
        assert!(h.registry.is_paint_only(circle.id));
        Lifecycle::on_unmount(&mut circle, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    // A fill that appears while the circle is on screen is on screen with
    // it, at its colour. A later animated change that nothing can run lands
    // at once: held for a replay, it would restart from a colour the screen
    // has already left.
    #[tokio::test]
    async fn a_fill_that_appears_on_a_mounted_circle_holds_no_replay() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, _t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let mut circle = CircleView::new().build(&mut ctx);
        mount(&mut circle, &scheduler, &h.registry);
        CircleView::filled(Color::RED).rebuild(&mut circle, &mut ctx);

        circle.scheduler = None;
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        CircleView::filled(Color::BLUE).rebuild(&mut circle, &mut ctx);
        assert_eq!(fill_field(&circle).value(), Color::BLUE);
        assert!(!fill_field(&circle).is_animating());
    }

    #[tokio::test]
    async fn a_fill_and_a_stroke_animated_before_mount_replay_at_mount() {
        let env = Environment::new();
        let h = crate::test_redraw::test_redraw_harness();
        let (scheduler, t0) = fixed_clock_scheduler();
        let mut ctx = h.build_context(&env);
        let view = |colour| CircleView::filled(colour).stroke(Stroke::new(colour, 1.0));
        let mut circle = view(Color::RED).build(&mut ctx);
        ctx.set_transaction(Transaction::animated(AnimationSpec::linear(
            Duration::from_millis(100),
        )));
        view(Color::BLUE).rebuild(&mut circle, &mut ctx);
        assert_eq!(attached_fields(&circle), 0);
        assert!(fill_field(&circle).is_animating());
        assert!(stroke_field(&circle).is_animating());

        mount(&mut circle, &scheduler, &h.registry);
        assert_eq!(attached_fields(&circle), 2);
        assert_eq!(scheduler.registration_stats().firing(), 2);
        assert_eq!(fill_field(&circle).value(), Color::RED);
        assert_eq!(stroke_field(&circle).value(), Color::RED);
        scheduler.fire_at(t0);
        scheduler.fire_at(t0 + Duration::from_millis(50));
        for field in [fill_field(&circle), stroke_field(&circle)] {
            assert_ne!(field.value(), Color::RED);
            assert_ne!(field.value(), Color::BLUE);
        }
        assert!(h.registry.is_paint_only(circle.id));
        scheduler.fire_at(t0 + Duration::from_millis(100));
        assert_eq!(fill_field(&circle).value(), Color::BLUE);
        assert_eq!(stroke_field(&circle).value(), Color::BLUE);
        Lifecycle::on_unmount(&mut circle, &ctx.lifecycle_context());
        assert_eq!(scheduler.registration_stats().firing(), 0);
    }

    #[test]
    fn test_circle_view_ellipse() {
        let view = CircleView::ellipse(30.0, 20.0);
        assert_eq!(view.ellipse_radii, Some((30.0, 20.0)));
    }

    #[test]
    fn test_circle_view_builder() {
        let view = CircleView::new().fill(Color::BLUE).radius(50.0);

        assert_eq!(view.fill, Some(Color::BLUE));
        assert_eq!(view.fixed_radius, Some(50.0));
    }

    #[test]
    fn test_circle_view_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = CircleView::filled(Color::RED);
        let element = view.build(&mut ctx);
        assert_eq!(element.fill, Some(Color::RED));
    }

    #[test]
    fn test_circle_view_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view1 = CircleView::filled(Color::RED);
        let mut element = view1.build(&mut ctx);

        let view2 = CircleView::filled(Color::BLUE);
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.fill, Some(Color::BLUE));
    }

    #[test]
    fn test_circle_element_layout_fixed() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = test_element(Some(Color::RED), None, Some(25.0), None);

        let size = element.layout(BoxConstraints::loose(Size::new(100.0, 100.0)), &mut ctx);
        assert_eq!(size, Size::new(50.0, 50.0));
    }

    #[test]
    fn test_circle_element_layout_fill() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = test_element(Some(Color::RED), None, None, None);

        // Non-square proposal - should use minimum dimension
        let size = element.layout(BoxConstraints::tight(Size::new(100.0, 200.0)), &mut ctx);
        assert_eq!(size, Size::new(100.0, 100.0));
    }

    #[test]
    fn test_circle_element_layout_ellipse() {
        let env = Environment::new();
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let mut element = test_element(Some(Color::RED), None, None, Some((30.0, 20.0)));

        let size = element.layout(BoxConstraints::loose(Size::new(100.0, 100.0)), &mut ctx);
        assert_eq!(size, Size::new(60.0, 40.0));
    }

    #[test]
    fn test_circle_element_render() {
        let mut render_ctx = RenderContext::new();
        let element = test_element(Some(Color::RED), None, Some(25.0), None);

        element.render(&mut render_ctx, Size::new(100.0, 100.0));
        assert_eq!(render_ctx.len(), 1);
    }

    #[test]
    fn test_circle_element_render_empty_bounds() {
        let mut render_ctx = RenderContext::new();
        let element = test_element(Some(Color::RED), None, Some(25.0), None);

        element.render(&mut render_ctx, Size::ZERO);
        assert!(render_ctx.is_empty());
    }

    #[test]
    fn test_circle_element_render_ellipse() {
        let mut render_ctx = RenderContext::new();
        let element = test_element(Some(Color::RED), None, None, Some((30.0, 20.0)));

        element.render(&mut render_ctx, Size::new(100.0, 100.0));
        assert_eq!(render_ctx.len(), 1);
    }

    #[test]
    fn test_circle_element_has_element_id() {
        let element = test_element(None, None, None, None);
        let _ = element.element_id();
    }

    #[test]
    fn test_circle_element_dirty_flags() {
        let mut element = test_element(None, None, None, None);

        // Initially dirty
        assert!(element.dirty_flags().rebuild_needed());

        // Can clear
        element.dirty_flags_mut().unwrap().clear_rebuild();
        assert!(!element.dirty_flags().rebuild_needed());
    }
}
