//! A content rebuild must be equivalent to clearing the layout owner.
//!
//! Each case runs under a hugging row, a stretching row and a stretching
//! column whose second child is flexible. The oracle compares every retained
//! element's placement and all CPU-recorded primitives after incremental
//! layout against a forced full layout of the SAME mounted final tree.
//! Identity, bindings and animation time stay fixed.
use super::*;
use crate::component::layout::Divider;
use crate::component::primitives::{ShaderFillView, StripedFill};
use crate::component::{
    CanvasView, CircleView, ElementNode, GraphicView, ImageView, LineView, RebuildOutcome, Spacer,
    SvgView,
};
use crate::composites::{
    CheckboxStyle, MenuIcon, MenuItem, MenuStyle, MenuView, ProgressBar, ProgressBarStyle,
    RadioButton, RadioButtonStyle, SearchField, Slider, SliderRange, SliderStyle, Spinner,
    SpinnerStyle, Stepper, StepperStyle, SwitchStyle, VerticalSlider, reactive_text,
};
use crate::graphic::{GraphicDocument, GraphicFit, GraphicIntent, GraphicQuality};
use crate::image::{ImageDocument, ImageFit, ImageSampling};
use crate::input::Shortcut;
use crate::layout::{Axis, Flexibility, Point, Rect};
use crate::render::Primitive;
use crate::style::{Shadow, TextStyle};
use crate::{SymbolLayer, SymbolRole, SymbolVariant};
use std::borrow::Cow;
use std::sync::Mutex;

type CaseFactory = Arc<dyn Fn(usize, &mut ReactiveContext<'_>) -> Box<dyn AnyView> + Send + Sync>;

/// The parent a case's subject is laid out in.
#[derive(Clone, Copy, Debug)]
enum Parent {
    /// A row that hugs its children.
    HuggingRow,
    /// A row stretched over the window.
    StretchingRow,
    /// A column stretched over the window whose second child is flexible. A
    /// flexible subject shares the spare height with it, so the subject's
    /// natural height decides both allocations.
    StretchingColumn,
}

fn placements(container: &ViewContainer) -> Vec<(ElementId, Vec<Rect>)> {
    fn visit(node: &dyn crate::component::AnyElement, out: &mut Vec<(ElementId, Vec<Rect>)>) {
        out.push((node.element_id(), node.cached_child_bounds().to_vec()));
        for child in node.children() {
            visit(child.as_ref(), out);
        }
    }
    let mut out = Vec::new();
    visit(container.reconciler.root().unwrap(), &mut out);
    out
}

/// One oracle run. `factory` describes the subject for a revision and
/// `change` moves a mounted case from revision 0 to a variant.
struct Case<'a> {
    name: &'a str,
    variants: usize,
    /// The change must take no full layout pass and leave the topology
    /// version alone.
    narrow: bool,
    /// The change must move a placement or a recorded primitive under at
    /// least one parent, so that no variant passes by changing nothing.
    visible: bool,
    factory: CaseFactory,
    change: &'a dyn Fn(&Observable<usize>, usize),
}

impl Case<'_> {
    fn run(&self) {
        for variant in 1..=self.variants {
            let mut changed = false;
            for parent in [
                Parent::HuggingRow,
                Parent::StretchingRow,
                Parent::StretchingColumn,
            ] {
                changed |= self.run_variant(parent, variant);
            }
            assert!(
                changed || !self.visible,
                "{} variant {variant}: the variant must change the output",
                self.name
            );
        }
    }

    /// Returns whether the change moved a placement or a recorded primitive.
    fn run_variant(&self, parent: Parent, variant: usize) -> bool {
        let name = self.name;
        let revision = Observable::new(0usize);
        let observed = revision.clone();
        let factory = Arc::clone(&self.factory);
        let (handle, tx) = test_runtime_and_channel();
        let view_factory: ViewFactory = Box::new(move || {
            let revision = observed.clone();
            let factory = Arc::clone(&factory);
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let value = ctx.read(&revision);
                let subject = DynView::new(factory(value, ctx));
                let fixed = RectView::filled(Color::BLUE).size(17.0, 19.0);
                let tree: Box<dyn AnyView> = match parent {
                    Parent::HuggingRow => Box::new(HStack::new((subject, fixed)).spacing(7.0)),
                    Parent::StretchingRow => Box::new(
                        HStack::new((subject, fixed))
                            .spacing(7.0)
                            .fill_width()
                            .fill_height(),
                    ),
                    Parent::StretchingColumn => Box::new(
                        VStack::new((subject, ProgressBar::determinate(0.4)))
                            .spacing(7.0)
                            .fill_width()
                            .fill_height(),
                    ),
                };
                DynView::new(tree)
            }))
        });
        let mut environment = Environment::new();
        static MEASURER: std::sync::OnceLock<TextMeasurer> = std::sync::OnceLock::new();
        environment.insert(MEASURER.get_or_init(TextMeasurer::new).clone());
        let mut container = ViewContainer::with_environment(view_factory, environment, handle, tx);
        container.resize(Size::new(400.0, 180.0));
        container.set_animation_time(std::time::Instant::now());
        container.rebuild();
        container.layout();
        let geometry_before = placements(&container);
        let primitives_before = container.render().to_vec();
        let full_before = container.full_relayout_passes();
        let structure_before = container.reconciler.structural_version();
        (self.change)(&revision, variant);
        container.rebuild();
        container.layout();
        let incremental_geometry = placements(&container);
        let incremental_primitives = container.render().to_vec();
        let full_after_incremental = container.full_relayout_passes();
        let structure_after = container.reconciler.structural_version();
        // The reference: the same mounted tree laid out from an empty owner.
        container.needs_full_relayout = true;
        container.needs_layout = true;
        container.layout();
        assert_eq!(
            container.full_relayout_passes(),
            full_after_incremental + 1,
            "{name} variant {variant}, {parent:?}: the reference full pass must run"
        );
        let reference_geometry = placements(&container);
        let reference_primitives = container.render().to_vec();
        assert_eq!(
            incremental_geometry, reference_geometry,
            "{name} variant {variant}, {parent:?}: incremental placement"
        );
        assert_eq!(
            incremental_primitives, reference_primitives,
            "{name} variant {variant}, {parent:?}: incremental primitives"
        );
        if self.narrow {
            assert_eq!(
                full_before, full_after_incremental,
                "{name} variant {variant}, {parent:?}: content must not fully relayout"
            );
            assert_eq!(
                structure_before, structure_after,
                "{name} variant {variant}, {parent:?}: content must not change topology"
            );
        }
        geometry_before != reference_geometry || primitives_before != reference_primitives
    }
}

fn set_revision(revision: &Observable<usize>, variant: usize) {
    revision.set(variant);
}

fn equivalent(name: &str, variants: usize, narrow: bool, factory: CaseFactory) {
    Case {
        name,
        variants,
        narrow,
        visible: false,
        factory,
        change: &set_revision,
    }
    .run();
}

/// A narrow case whose every variant changes what is laid out or painted.
fn visibly_equivalent(name: &str, variants: usize, factory: CaseFactory) {
    Case {
        name,
        variants,
        narrow: true,
        visible: true,
        factory,
        change: &set_revision,
    }
    .run();
}

macro_rules! leaf_case {
    ($name:ident, $variants:expr, |$v:ident, $ctx:ident| $body:expr) => {
        #[test]
        fn $name() {
            equivalent(
                stringify!($name),
                $variants,
                true,
                Arc::new(|$v, $ctx| Box::new($body)),
            );
        }
    };
}

leaf_case!(rect_content_equivalence, 6, |v, _ctx| {
    let base = RectView::filled(Color::RED).size(20.0, 30.0);
    match v {
        1 => base.fill(Color::GREEN),
        2 => base.stroke(Stroke::new(Color::BLUE, 3.0)),
        3 => base.corner_radius(6.0),
        4 => base.size(60.0, 40.0),
        5 => base.shadow(Shadow::drop(2.0, 3.0, 4.0, Color::BLACK)),
        6 => base.backdrop_blur(4.0),
        _ => base,
    }
});
leaf_case!(circle_content_equivalence, 4, |v, _ctx| {
    let base = CircleView::filled(Color::RED).radius(10.0);
    match v {
        1 => base.fill(Color::GREEN),
        2 => base.stroke(Stroke::new(Color::BLUE, 3.0)),
        3 => base.radius(30.0),
        4 => base.radii(15.0, 25.0),
        _ => base,
    }
});
leaf_case!(line_content_equivalence, 4, |v, _ctx| {
    let base = LineView::new(
        Point::ZERO,
        Point::new(20.0, 10.0),
        Stroke::new(Color::RED, 2.0),
    );
    match v {
        1 => base.color(Color::GREEN),
        2 => base.width(5.0),
        3 => base.dashed(4.0, 3.0),
        4 => LineView::new(
            Point::new(5.0, 3.0),
            Point::new(70.0, 20.0),
            Stroke::new(Color::RED, 2.0),
        ),
        _ => base,
    }
});
leaf_case!(divider_content_equivalence, 3, |v, _ctx| {
    let base = Divider::vertical();
    match v {
        1 => base.color(Color::RED),
        2 => base.thickness(5.0),
        3 => base.inset(3.0),
        _ => base,
    }
});
leaf_case!(spacer_content_equivalence, 1, |v, _ctx| Spacer::min(
    if v == 0 { 3.0 } else { 35.0 }
));
leaf_case!(empty_content_equivalence, 1, |_v, _ctx| Empty);
leaf_case!(canvas_content_equivalence, 1, |v, _ctx| CanvasView::new(
    move |ctx, size| {
        ctx.add(Primitive::filled_rect(
            Rect::new(Point::ZERO, size),
            if v == 0 { Color::RED } else { Color::GREEN },
        ));
    }
));

const SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="20" height="16"><path d="M0 0 H20 V16 H0Z" fill="#fff"/></svg>"##;

#[test]
fn graphic_content_equivalence() {
    let document = Arc::new(GraphicDocument::from_svg(SVG, GraphicIntent::Artwork).unwrap());
    let replacement = Arc::new(GraphicDocument::from_svg(SVG, GraphicIntent::Logo).unwrap());
    equivalent(
        "GraphicView",
        6,
        true,
        Arc::new(move |v, _| {
            let base = GraphicView::new(if v == 1 {
                replacement.clone()
            } else {
                document.clone()
            });
            Box::new(match v {
                2 => base.size(65.0, 35.0),
                3 => base.fit(GraphicFit::Fill),
                4 => base.quality(GraphicQuality::Symbolic),
                5 => base.tint(Color::RED),
                6 => base.accessibility_label("art"),
                _ => base,
            })
        }),
    );
}
#[test]
fn image_content_equivalence() {
    let document =
        Arc::new(ImageDocument::from_bytes(16, 16, 1.0, vec![255; 16 * 16 * 4]).unwrap());
    let replacement =
        Arc::new(ImageDocument::from_bytes(24, 8, 1.0, vec![128; 24 * 8 * 4]).unwrap());
    equivalent(
        "ImageView",
        6,
        true,
        Arc::new(move |v, _| {
            let base = ImageView::new(if v == 1 {
                replacement.clone()
            } else {
                document.clone()
            });
            Box::new(match v {
                2 => base.size(65.0, 35.0),
                3 => base.fit(ImageFit::Fill),
                4 => base.sampling(ImageSampling::Nearest),
                5 => base.opacity(0.4),
                6 => base.accessibility_label("image"),
                _ => base,
            })
        }),
    );
}
#[test]
fn svg_content_equivalence() {
    let document = Arc::new(crate::svg::SvgDocument::from_str(SVG).unwrap());
    let replacement = Arc::new(crate::svg::SvgDocument::from_str(SVG).unwrap());
    equivalent(
        "SvgView",
        3,
        true,
        Arc::new(move |v, _| {
            let base = SvgView::new(if v == 1 {
                replacement.clone()
            } else {
                document.clone()
            });
            Box::new(match v {
                2 => base.size(65.0, 35.0),
                3 => base.tint(Color::RED),
                _ => base,
            })
        }),
    );
}
#[test]
fn symbol_content_equivalence() {
    let document = Arc::new(SymbolDocument::from_svg(SVG).unwrap());
    let replacement = Arc::new(SymbolDocument::from_svg(SVG).unwrap());
    equivalent(
        "SymbolView",
        6,
        true,
        Arc::new(move |v, _| {
            let base = SymbolView::new(if v == 1 {
                replacement.clone()
            } else {
                document.clone()
            });
            Box::new(match v {
                2 => base.size(65.0, 35.0),
                3 => base.tint(Color::RED),
                4 => base.variant("alternate"),
                5 => base.accessibility_label("symbol"),
                6 => base.crisp_edges(true),
                _ => base,
            })
        }),
    );
}
#[test]
fn shader_content_equivalence() {
    use crate::render::{
        ShaderLayout, ShaderRegistry, ShaderSchema, ShaderSource, ShaderUniforms, UniformKind,
    };
    let schema = ShaderSchema::paint().with_uniform("value", UniformKind::Float);
    let mut registry = ShaderRegistry::default();
    let first = registry.register("first", ShaderSource::Wgsl(""), schema.clone());
    let second = registry.register("second", ShaderSource::Wgsl(""), schema.clone());
    let layout = Arc::new(ShaderLayout::from_schema(&schema));
    equivalent(
        "ShaderFillView",
        3,
        true,
        Arc::new(move |v, _| {
            let mut uniforms = ShaderUniforms::new(layout.clone());
            uniforms.set_float("value", if v == 2 { 0.8 } else { 0.2 });
            let view = ShaderFillView::new(if v == 1 { second } else { first }, uniforms);
            Box::new(if v == 3 { view.size(65.0, 35.0) } else { view })
        }),
    );
}
leaf_case!(striped_fill_content_equivalence, 4, |v, _ctx| {
    let base = StripedFill::new(if v == 1 { Color::GREEN } else { Color::RED });
    match v {
        2 => base.angle_degrees(25.0),
        3 => base.stripe_width(3.0),
        4 => base.gap_width(6.0),
        _ => base,
    }
});
leaf_case!(text_field_content_equivalence, 8, |v, ctx| {
    let binding = ctx.state(0, String::new);
    let base = TextField::new(binding);
    match v {
        1 => base.placeholder("longer placeholder"),
        2 => base.secure(true),
        3 => base.disabled(true),
        4 => base.error(true),
        5 => base.style(TextFieldStyle {
            min_size: Size::new(220.0, 45.0),
            font_size: 20.0,
            ..TextFieldStyle::default()
        }),
        6 => base.numeric(),
        7 => base.max_length(12),
        8 => base.select_all_on_focus(true),
        _ => base,
    }
});
leaf_case!(search_field_content_equivalence, 3, |v, ctx| {
    let base = SearchField::new(ctx.state(0, String::new));
    match v {
        1 => base.placeholder("Find a longer name"),
        2 => base.disabled(true),
        3 => base.style(TextFieldStyle {
            min_size: Size::new(220.0, 45.0),
            ..TextFieldStyle::default()
        }),
        _ => base,
    }
});
leaf_case!(checkbox_content_equivalence, 4, |v, ctx| {
    let base = Checkbox::new(ctx.state(0, || false));
    match v {
        1 => base.disabled(true),
        2 => base.accessibility_label("selected"),
        3 => base.style(CheckboxStyle {
            size: Size::new(28.0, 24.0),
            ..CheckboxStyle::default()
        }),
        4 => base.style(CheckboxStyle {
            background: Color::RED,
            ..CheckboxStyle::default()
        }),
        _ => base,
    }
});
leaf_case!(switch_content_equivalence, 4, |v, ctx| {
    let base = Switch::new(ctx.state(0, || false));
    match v {
        1 => base.disabled(true),
        2 => base.accessibility_label("enabled"),
        3 => base.style(SwitchStyle {
            size: Size::new(60.0, 35.0),
            ..SwitchStyle::default()
        }),
        4 => base.style(SwitchStyle {
            track_background: Color::RED,
            ..SwitchStyle::default()
        }),
        _ => base,
    }
});
leaf_case!(radio_button_content_equivalence, 5, |v, ctx| {
    let base = RadioButton::new(ctx.state(0, || 0usize), usize::from(v != 1));
    match v {
        2 => base.disabled(true),
        3 => base.accessibility_label("choice"),
        4 => base.style(RadioButtonStyle {
            size: Size::new(28.0, 24.0),
            ..RadioButtonStyle::default()
        }),
        5 => base.style(RadioButtonStyle {
            background: Color::RED,
            ..RadioButtonStyle::default()
        }),
        _ => base,
    }
});
leaf_case!(progress_content_equivalence, 4, |v, _ctx| {
    let base = ProgressBar::determinate(if v == 1 { 0.7 } else { 0.2 });
    match v {
        2 => base.style(ProgressBarStyle {
            height: 20.0,
            ..ProgressBarStyle::default()
        }),
        3 => base.style(ProgressBarStyle {
            fill_color: Color::RED,
            ..ProgressBarStyle::default()
        }),
        4 => ProgressBar::indeterminate(),
        _ => base,
    }
});
leaf_case!(spinner_content_equivalence, 3, |v, _ctx| Spinner::new()
    .style(match v {
        1 => SpinnerStyle {
            diameter: 35.0,
            ..SpinnerStyle::default()
        },
        2 => SpinnerStyle {
            arc_color: Color::RED,
            ..SpinnerStyle::default()
        },
        3 => SpinnerStyle {
            period_secs: 2.0,
            segment_count: 12,
            ..SpinnerStyle::default()
        },
        _ => SpinnerStyle::default(),
    }));
leaf_case!(slider_content_equivalence, 5, |v, ctx| {
    let base = Slider::new(ctx.state(0, || 0.5));
    match v {
        1 => base.range(SliderRange::stepped(0.0, 2.0, 0.2)),
        2 => base.disabled(true),
        3 => base.accessibility_label("level"),
        4 => base.style(SliderStyle {
            thumb_diameter: 25.0,
            ..SliderStyle::default()
        }),
        5 => base.style(SliderStyle {
            fill_color: Color::RED,
            ..SliderStyle::default()
        }),
        _ => base,
    }
});
leaf_case!(vertical_slider_content_equivalence, 5, |v, ctx| {
    let base = VerticalSlider::new(ctx.state(0, || 0.5));
    match v {
        1 => base.range(SliderRange::stepped(0.0, 2.0, 0.2)),
        2 => base.disabled(true),
        3 => base.accessibility_label("level"),
        4 => base.style(SliderStyle {
            thumb_diameter: 25.0,
            ..SliderStyle::default()
        }),
        5 => base.style(SliderStyle {
            fill_color: Color::RED,
            ..SliderStyle::default()
        }),
        _ => base,
    }
});
leaf_case!(stepper_content_equivalence, 5, |v, ctx| {
    let base = Stepper::new(
        ctx.state(0, || 0.5),
        if v == 1 {
            SliderRange::stepped(0.0, 2.0, 0.2)
        } else {
            SliderRange::new(0.0, 1.0)
        },
    );
    match v {
        2 => base.disabled(true),
        3 => base.accessibility_label("level"),
        4 => base.style(StepperStyle {
            button_size: 35.0,
            ..StepperStyle::default()
        }),
        5 => base.style(StepperStyle {
            button_background: Color::RED,
            ..StepperStyle::default()
        }),
        _ => base,
    }
});
#[test]
fn reactive_text_content_equivalence() {
    let value = Observable::new(3usize);
    equivalent(
        "ReactiveText",
        3,
        true,
        Arc::new(move |v, _| {
            let base = reactive_text(value.clone(), |n| n.to_string())
                .candidates(vec![Cow::Borrowed("999")]);
            Box::new(match v {
                1 => base.candidates(vec![Cow::Borrowed("123456789")]),
                2 => base.text_style(TextStyle::default().font_size(25.0)),
                3 => base.fallback_min_width(110.0),
                _ => base,
            })
        }),
    );
}

leaf_case!(menu_content_equivalence, 5, |v, _ctx| {
    let rows = match v {
        1 => vec![MenuItem::new("a", "A much longer action")],
        2 => vec![MenuItem::new("a", "Action"), MenuItem::new("b", "Another")],
        3 => vec![MenuItem::new("a", "Action").checked(true).enabled(false)],
        _ => vec![MenuItem::new("a", "Action")],
    };
    let mut style = MenuStyle::default();
    if v == 4 {
        style.sizing.item_height = 40.0;
    }
    if v == 5 {
        style.colors.background = Color::RED;
    }
    MenuView::new(rows).style(style)
});

const WIDE_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="40" height="10"><path d="M0 0 H40 V10 H0Z" fill="#fff"/></svg>"##;

/// A document of another intrinsic size changes the size the view reports.
#[test]
fn a_document_of_another_intrinsic_size_is_equivalent() {
    let graphic = [SVG, WIDE_SVG]
        .map(|svg| Arc::new(GraphicDocument::from_svg(svg, GraphicIntent::Artwork).unwrap()));
    visibly_equivalent(
        "GraphicView document",
        1,
        Arc::new(move |v, _| Box::new(GraphicView::new(graphic[v].clone()))),
    );
    let svg = [SVG, WIDE_SVG].map(|svg| Arc::new(crate::svg::SvgDocument::from_str(svg).unwrap()));
    visibly_equivalent(
        "SvgView document",
        1,
        Arc::new(move |v, _| Box::new(SvgView::new(svg[v].clone()))),
    );
    let symbol = [SVG, WIDE_SVG].map(|svg| Arc::new(SymbolDocument::from_svg(svg).unwrap()));
    visibly_equivalent(
        "SymbolView document",
        1,
        Arc::new(move |v, _| Box::new(SymbolView::new(symbol[v].clone()))),
    );
}

/// A named variant paints other layers of the same document.
#[test]
fn symbol_variant_equivalence() {
    let layer = |width| {
        SymbolLayer::new(
            SymbolRole::Primary,
            vec![Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, width, 16.0),
                Color::RED,
            )],
        )
    };
    let document = Arc::new(
        SymbolDocument::from_variants(
            Size::new(20.0, 16.0),
            vec![
                SymbolVariant::new("default", vec![layer(20.0)]),
                SymbolVariant::new("alternate", vec![layer(8.0)]),
            ],
        )
        .unwrap(),
    );
    visibly_equivalent(
        "SymbolView variant",
        1,
        Arc::new(move |v, _| {
            let base = SymbolView::new(document.clone());
            Box::new(if v == 1 {
                base.variant("alternate")
            } else {
                base
            })
        }),
    );
}

/// The pill behind a reactive text inflates the slot by its padding.
#[test]
fn reactive_text_background_and_padding_equivalence() {
    let value = Observable::new(3usize);
    let text = move || {
        reactive_text(value.clone(), |n| n.to_string()).candidates(vec![Cow::Borrowed("999")])
    };
    let plain = text.clone();
    visibly_equivalent(
        "ReactiveText background",
        2,
        Arc::new(move |v, _| {
            let base = plain();
            Box::new(match v {
                1 => base.background_color_fn(|_| Color::RED),
                2 => base.background_color_fn(|_| Color::RED).padding(9.0, 5.0),
                _ => base,
            })
        }),
    );
    visibly_equivalent(
        "ReactiveText padding",
        1,
        Arc::new(move |v, _| {
            let base = text().background_color_fn(|_| Color::RED);
            Box::new(if v == 1 {
                base.padding(9.0, 5.0)
            } else {
                base.padding(2.0, 1.0)
            })
        }),
    );
}

/// The style fields a control's own size is computed from.
#[test]
fn control_size_fields_are_equivalent() {
    visibly_equivalent(
        "Stepper label width and spacing",
        2,
        Arc::new(|v, ctx| {
            let base = Stepper::new(ctx.state(0, || 0.5), SliderRange::new(0.0, 1.0));
            Box::new(match v {
                1 => base.style(StepperStyle {
                    label_min_width: 70.0,
                    ..StepperStyle::default()
                }),
                2 => base.style(StepperStyle {
                    spacing: 12.0,
                    ..StepperStyle::default()
                }),
                _ => base,
            })
        }),
    );
    let slider_style = |v| match v {
        1 => SliderStyle {
            track_thickness: 20.0,
            ..SliderStyle::default()
        },
        2 => SliderStyle {
            thumb_diameter: 25.0,
            ..SliderStyle::default()
        },
        _ => SliderStyle::default(),
    };
    visibly_equivalent(
        "Slider track thickness and thumb diameter",
        2,
        Arc::new(move |v, ctx| Box::new(Slider::new(ctx.state(0, || 0.5)).style(slider_style(v)))),
    );
    visibly_equivalent(
        "VerticalSlider track thickness and thumb diameter",
        2,
        Arc::new(move |v, ctx| {
            Box::new(VerticalSlider::new(ctx.state(0, || 0.5)).style(slider_style(v)))
        }),
    );
    visibly_equivalent(
        "ProgressBar height",
        1,
        Arc::new(|v, _| {
            let mut style = ProgressBarStyle::default();
            if v == 1 {
                style.height = 20.0;
            }
            Box::new(ProgressBar::determinate(0.2).style(style))
        }),
    );
}

/// A row that gains an icon or a shortcut hint reserves a column for it. The
/// menu has no children, so the new width needs no full pass.
#[test]
fn menu_icon_and_shortcut_columns_are_equivalent() {
    visibly_equivalent(
        "MenuView columns",
        2,
        Arc::new(|v, _| {
            let row = MenuItem::new("a", "Action");
            let rows = vec![match v {
                1 => row.icon(MenuIcon::new(|| Empty)),
                2 => row.shortcut(Shortcut::logical(
                    Key::Character('s'),
                    Modifiers::primary_shortcut(),
                )),
                _ => row,
            }];
            // Content-sized, so the width is the sum of the columns.
            Box::new(MenuView::new(rows).style(MenuStyle::new().no_min_width()))
        }),
    );
}

/// A write to the field's own binding reaches the field without its parent
/// being described again.
#[test]
fn text_field_value_written_through_its_binding_is_equivalent() {
    let binding: Arc<Mutex<Option<Binding<String>>>> = Arc::default();
    let created = binding.clone();
    Case {
        name: "TextField value",
        variants: 1,
        narrow: true,
        visible: true,
        factory: Arc::new(move |_, ctx| {
            let value = ctx.state(0, String::new);
            *created.lock().unwrap() = Some(value.clone());
            Box::new(TextField::new(value))
        }),
        change: &|_, _| {
            let value = binding.lock().unwrap();
            value.as_ref().unwrap().set("a typed value".to_string());
        },
    }
    .run();
}

/// A field is marked together with the subtree of the parent that describes
/// it, so a new description from that parent reaches it.
#[test]
fn a_redescribed_text_field_changes_what_is_shown() {
    visibly_equivalent(
        "TextField description",
        3,
        Arc::new(|v, ctx| {
            let base = TextField::new(ctx.state(0, String::new));
            Box::new(match v {
                1 => base.placeholder("longer placeholder"),
                2 => base.disabled(true),
                3 => base.style(TextFieldStyle {
                    min_size: Size::new(220.0, 45.0),
                    font_size: 20.0,
                    ..TextFieldStyle::default()
                }),
                _ => base,
            })
        }),
    );
    visibly_equivalent(
        "SearchField description",
        1,
        Arc::new(|v, ctx| {
            let base = SearchField::new(ctx.state(0, String::new));
            Box::new(if v == 1 {
                base.placeholder("Find a longer name")
            } else {
                base
            })
        }),
    );
}

/// `Slider` and `VerticalSlider` share an element type, so a slot that swaps
/// one for the other rebuilds the element with another orientation. The
/// slider next to it is flexible too and takes what the slot leaves.
#[test]
fn a_slot_swapping_slider_orientation_next_to_a_second_slider_is_equivalent() {
    for column in [false, true] {
        visibly_equivalent(
            "Slider orientation",
            1,
            Arc::new(move |v, ctx| {
                let slot: Box<dyn AnyView> = if v == 1 {
                    Box::new(VerticalSlider::new(ctx.state(0, || 0.5)))
                } else {
                    Box::new(Slider::new(ctx.state(0, || 0.5)))
                };
                let children = (DynView::new(slot), Slider::new(ctx.state(1, || 0.25)));
                if column {
                    Box::new(VStack::new(children).spacing(5.0).frame_size(260.0, 120.0))
                } else {
                    Box::new(HStack::new(children).spacing(5.0).frame_size(260.0, 120.0))
                }
            }),
        );
    }
}

macro_rules! conservative_case {
    ($name:ident, $variants:expr, |$v:ident, $ctx:ident| $body:expr) => {
        #[test]
        fn $name() {
            equivalent(
                stringify!($name),
                $variants,
                false,
                Arc::new(|$v, $ctx| Box::new($body)),
            );
        }
    };
}
conservative_case!(checkbox_with_label_equivalence, 2, |v, ctx| {
    Checkbox::new(ctx.state(0, || false))
        .disabled(v == 2)
        .with_label(if v == 1 { "A longer label" } else { "Short" })
});
conservative_case!(switch_with_label_equivalence, 2, |v, ctx| {
    Switch::new(ctx.state(0, || false))
        .disabled(v == 2)
        .with_label(if v == 1 { "A longer label" } else { "Short" })
});
conservative_case!(truncating_text_equivalence, 4, |v, _ctx| {
    let base = crate::component::primitives::truncating_text_with_tooltip(if v == 1 {
        "A much longer potentially truncating label"
    } else {
        "Label"
    });
    match v {
        2 => base.font_size(24.0),
        3 => base.color(Color::RED),
        4 => base.tooltip_delay(Duration::from_millis(50)),
        _ => base,
    }
});
conservative_case!(radio_group_equivalence, 2, |v, ctx| {
    let selection = ctx.state(0, || 0usize);
    let base = crate::composites::RadioGroup::new((
        RadioButton::new(selection.clone(), 0),
        RadioButton::new(selection, 1),
    ));
    match v {
        1 => base.spacing(25.0),
        2 => base.accessibility_label("Group"),
        _ => base,
    }
});
conservative_case!(link_equivalence, 5, |v, _ctx| {
    let base = crate::composites::Link::new(if v == 1 { "A much longer link" } else { "Link" });
    match v {
        2 => base.font_size(24.0),
        3 => base.color(Color::RED),
        4 => base.disabled(true),
        5 => base.href("https://example.invalid/"),
        _ => base,
    }
});
conservative_case!(selectable_label_equivalence, 4, |v, _ctx| {
    let base = crate::composites::SelectableLabel::new(if v == 1 {
        "A much longer label"
    } else {
        "Label"
    });
    match v {
        2 => base.font_size(24.0),
        3 => base.color(Color::RED),
        4 => base.selection_color(Color::BLUE),
        _ => base,
    }
});
conservative_case!(stable_text_slot_equivalence, 3, |v, _ctx| {
    crate::composites::StableTextSlot::new(
        TextView::new(if v == 1 { "Longer content" } else { "Text" }),
        TextStyle::default().font_size(if v == 2 { 25.0 } else { 14.0 }),
    )
    .candidates(vec![Cow::Borrowed(if v == 3 {
        "123456789"
    } else {
        "999"
    })])
});
conservative_case!(list_row_equivalence, 3, |v, _ctx| {
    crate::composites::List::new(vec![v], |index| {
        RectView::filled(if *index == 1 { Color::RED } else { Color::BLUE })
            .size(if *index == 2 { 55.0 } else { 20.0 }, 20.0)
    })
    .selection_color(if v == 3 { Color::RED } else { Color::BLUE })
});
conservative_case!(list_equivalence, 3, |v, _ctx| {
    crate::composites::List::new(if v == 1 { vec![1, 2, 3] } else { vec![1, 2] }, |_| {
        RectView::filled(Color::RED).size(20.0, 20.0)
    })
    .accessibility_label(if v == 2 { "Updated list" } else { "List" })
    .spacing(if v == 3 { 15.0 } else { 0.0 })
});
conservative_case!(disclosure_equivalence, 2, |v, ctx| {
    crate::composites::Disclosure::new(
        ctx.state(0, || true),
        TextView::new(if v == 1 { "A longer header" } else { "Header" }),
        RectView::filled(Color::RED).size(if v == 2 { 60.0 } else { 20.0 }, 20.0),
    )
});
conservative_case!(tab_bar_equivalence, 4, |v, _ctx| {
    let base = crate::component::data::TabBar::new(
        usize::from(v == 1),
        if v == 2 {
            vec!["First", "Second", "Third"]
        } else {
            vec!["First", "Second"]
        },
        |_| {},
    );
    match v {
        3 => base.height(50.0),
        4 => base.active_background(Color::RED),
        _ => base,
    }
});
conservative_case!(tab_strip_equivalence, 3, |v, _ctx| {
    let mut children: Vec<Box<dyn AnyView>> =
        vec![Box::new(RectView::filled(Color::RED).size(20.0, 20.0))];
    if v == 1 {
        children.push(Box::new(RectView::filled(Color::BLUE).size(30.0, 25.0)));
    }
    let base = crate::component::data::TabStrip::new(children);
    match v {
        2 => base.spacing(20.0),
        3 => base.alignment(crate::layout::VerticalAlignment::Bottom),
        _ => base,
    }
});
conservative_case!(alignment_guide_equivalence, 1, |v, _ctx| {
    crate::component::layout::AlignmentGuide::vertical(
        RectView::filled(Color::RED).size(20.0, 20.0),
        crate::layout::VerticalAlignment::Center,
        if v == 1 { 5.0 } else { 10.0 },
    )
});
conservative_case!(overlay_layer_equivalence, 1, |_v, _ctx| {
    crate::overlay::layer::OverlayLayer
});

/// A transparent wrapper: it lays its child out under its own constraints
/// and forwards what a stack reads from a child.
struct PassThroughElement {
    id: ElementId,
    child: ElementNode,
    bounds: [Rect; 1],
}

impl PassThroughElement {
    fn around(child: &dyn AnyView, ctx: &mut BuildContext) -> Self {
        Self {
            id: ElementId::new(),
            child: child.build_any(ctx),
            bounds: [Rect::ZERO],
        }
    }
}

impl Element for PassThroughElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.child.render(ctx, size);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.bounds
    }

    fn flexibility(&self) -> Flexibility {
        self.child.flexibility()
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        self.child.wants_fill(axis)
    }
}

/// Applies its child's new description itself and reports no change: the
/// under-report the oracle exists to catch.
struct Unreported<V>(V);

impl<V: View> View for Unreported<V> {
    type Element = PassThroughElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        PassThroughElement::around(&self.0, ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let child = element
            .child
            .as_any_mut()
            .downcast_mut::<V::Element>()
            .expect("the child keeps its type");
        let _ = self.0.rebuild(child, ctx);
        RebuildOutcome::NoChange
    }
}

/// The oracle's negative control: a size change that nobody reported leaves
/// the incremental placement behind the reference pass.
#[test]
#[should_panic(expected = "incremental placement")]
fn an_unreported_size_change_fails_the_placement_compare() {
    equivalent(
        "unreported size",
        1,
        false,
        Arc::new(|v, _| {
            let width = if v == 1 { 60.0 } else { 20.0 };
            Box::new(Unreported(RectView::filled(Color::RED).size(width, 30.0)))
        }),
    );
}

/// Reconciles its child and reports any change below it as a content change.
struct AsContent<V>(V);

impl<V: View> View for AsContent<V> {
    type Element = PassThroughElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        PassThroughElement::around(&self.0, ctx)
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let (outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.0, element.child.as_mut(), ctx);
        assert!(matched, "the child keeps its type");
        if outcome.any_change() {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        }
    }
}

/// What a stack reads from a child is read again whenever that child changed,
/// because every ancestor on the reconciled path merges the child's outcome
/// and is recorded as layout-changed itself. A divider's axis decides whether
/// the row stretches it over its height, and the stretched divider is a
/// relayout boundary, so a pass that re-laid the divider alone would leave
/// the row as it was.
#[test]
fn a_changed_fill_axis_of_a_tight_leaf_re_lays_its_row_incrementally() {
    let vertical = Observable::new(true);
    let observed = vertical.clone();
    let (handle, tx) = test_runtime_and_channel();
    let factory: ViewFactory = Box::new(move || {
        let observed = observed.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let divider = if ctx.read(&observed) {
                Divider::vertical()
            } else {
                Divider::horizontal()
            };
            HStack::new((
                RectView::filled(Color::BLUE).size(20.0, 100.0),
                AsContent(divider.thickness(6.0)),
                RectView::filled(Color::RED).size(20.0, 20.0),
            ))
            .spacing(0.0)
        }))
    });
    let mut container = ViewContainer::new(factory, handle, tx);
    container.resize(Size::new(300.0, 150.0));
    container.rebuild();
    container.layout();

    fn row(node: &dyn AnyElement) -> Option<&dyn AnyElement> {
        if node.children().len() == 3 {
            return Some(node);
        }
        node.children().iter().find_map(|child| row(child.as_ref()))
    }
    let placed = |container: &ViewContainer| {
        row(container.reconciler.root().unwrap())
            .expect("the row is mounted")
            .cached_child_bounds()
            .to_vec()
    };
    let divider = row(container.reconciler.root().unwrap())
        .unwrap()
        .children()[1]
        .children()[0]
        .element_id();
    let before = placed(&container);
    assert_eq!(
        before[1].size,
        Size::new(6.0, 100.0),
        "the row stretches a vertical divider over its height"
    );
    assert!(
        container
            .layout_owner
            .last_constraints(divider)
            .is_some_and(|constraints| constraints.is_tight()),
        "the stretched divider is a relayout boundary"
    );
    assert_eq!(before[2].origin.x, 26.0);
    let full = container.full_relayout_passes();
    let structural = container.reconciler.structural_version();

    vertical.set(false);
    container.rebuild();
    container.layout();

    let after = placed(&container);
    assert_eq!(
        after[1].size,
        Size::new(0.0, 6.0),
        "the row measures a horizontal divider loosely"
    );
    assert_eq!(
        after[2].origin.x, 20.0,
        "the row is laid out again and its last child follows the divider"
    );
    assert_eq!(
        container.full_relayout_passes(),
        full,
        "a content change takes the incremental path"
    );
    assert_eq!(container.reconciler.structural_version(), structural);
}

#[test]
fn a_divider_axis_change_is_structural_and_equivalent() {
    let environment = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&environment);
    let mut element = Divider::vertical().build(&mut ctx);
    assert!(
        Divider::horizontal()
            .rebuild_outcome(&mut element, &mut ctx)
            .is_structural()
    );
    equivalent(
        "Divider orientation",
        1,
        false,
        Arc::new(|v, _| {
            Box::new(if v == 0 {
                Divider::vertical()
            } else {
                Divider::horizontal()
            })
        }),
    );
}

#[test]
fn parent_driven_legacy_leaf_ticks_keep_unrelated_boundary() {
    for kind in 0..4 {
        let revision = Observable::new(false);
        let observed = revision.clone();
        let renders = Arc::new(AtomicUsize::new(0));
        let counted = renders.clone();
        // Retain the closure identity across descriptions.
        let canvas = CanvasView::new(move |ctx, size| {
            counted.fetch_add(1, Ordering::Relaxed);
            ctx.fill_rect(Rect::new(Point::ZERO, size), Color::BLUE);
        });
        let (handle, tx) = test_runtime_and_channel();
        let factory: ViewFactory = Box::new(move || {
            let observed = observed.clone();
            let canvas = canvas.clone();
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let changed = ctx.read(&observed);
                let leaf: Box<dyn AnyView> = match kind {
                    0 => Box::new(
                        RectView::filled(if changed { Color::GREEN } else { Color::RED })
                            .size(30.0, 20.0),
                    ),
                    1 => Box::new(ProgressBar::determinate(if changed { 0.8 } else { 0.2 })),
                    2 => Box::new(Checkbox::new(ctx.state(0, || false)).disabled(changed)),
                    // A NoChange control: this replaces the binding, and a
                    // binding replacement is not a reported change. The leaf
                    // repaints because the scope's rebuild marked it.
                    _ => Box::new(Checkbox::new(ctx.state(usize::from(changed), || changed))),
                };
                VStack::new((
                    DynView::new(leaf),
                    crate::composites::RepaintBoundary::new(canvas.clone().frame_size(40.0, 40.0)),
                ))
            }))
        });
        let mut container = ViewContainer::new(factory, handle, tx);
        container.resize(Size::new(200.0, 160.0));
        container.rebuild();
        container.layout();
        let recorded = container.render_recorded();
        let capture = recorded.boundary_slices()[0].capture_id;
        let original_primitives = recorded.primitives().to_vec();
        let render_count = renders.load(Ordering::Relaxed);
        let full_count = container.full_relayout_passes();
        revision.set(true);
        container.rebuild();
        container.layout();
        let recorded = container.render_recorded();
        let next_capture = recorded.boundary_slices()[0].capture_id;
        if kind == 3 {
            assert_ne!(
                original_primitives,
                recorded.primitives(),
                "the parent-provided checked binding must change the recorded checkbox paint"
            );
        }
        assert_eq!(
            capture, next_capture,
            "legacy leaf {kind}: boundary capture must survive"
        );
        assert_eq!(
            render_count,
            renders.load(Ordering::Relaxed),
            "legacy leaf {kind}: boundary child must not render"
        );
        assert_eq!(
            full_count,
            container.full_relayout_passes(),
            "legacy leaf {kind}: parent rebuild must use incremental layout"
        );
    }
}
