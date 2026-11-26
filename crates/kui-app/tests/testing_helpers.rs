//! Coverage for `kui_app::testing` input helpers (`with_root`,
//! `tapped_with_root`, `pointer_click`, `wheel_lines`, `wheel_pixels`,
//! `wheel_sequence`, `key_char`, `key_text`, `key_named`, `resize`,
//! `resize_logical`, `wait_for_glyphs`) and `Drawn::check_equivalent`
//! (including negative controls rejecting mismatches).

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{
    Drawn, Env, Harness, Modifiers, NamedKey, Tapped, shared_font_library, tap,
};
use kui_core::input::{Event, Handled, Key, WheelPhase};
use kui_core::node::{MountSpec, NodeFlags, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, EventCx, PaintCx, Rd, TextConfig, lane};
use kui_core::slots::At;
use kui_records::{DeltaCapacity, FrameDelta, Paint, PaletteEntry, PropId, RowLocal, SegmentId};
use kui_text::{DeclaredStyles, StyleId, TextStyle};
use kui_types::Color;

struct Recorder {
    clicks: u32,
    wheel_dy: f32,
    momentum_events: u32,
    typed: String,
    cmd_a: bool,
    named_keys: Vec<(NamedKey, Modifiers)>,
    style: Option<StyleId>,
}

impl Recorder {
    fn new(style: Option<StyleId>) -> Self {
        Self {
            clicks: 0,
            wheel_dy: 0.0,
            momentum_events: 0,
            typed: String::new(),
            cmd_a: false,
            named_keys: Vec::new(),
            style,
        }
    }
}

impl Body for Recorder {
    fn measure(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut kui_core::phase::MeasureCx<'_>,
    ) -> kui_types::Size {
        cx.constraints()
            .constrain(kui_types::Size::new(200.0, 100.0))
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect(
            [0.0, 0.0, 200.0, 100.0],
            Paint::Literal(Color::rgb(30, 40, 50)),
        );
        if let Some(style) = self.style {
            cx.text_str(
                [10.0, 10.0],
                "Helper OK",
                style,
                kui_core::layout::Align2::LEFT_TOP,
                Paint::Literal(Color::WHITE),
            );
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        match event {
            Event::Down { .. } => {
                cx.focus();
                Handled::Yes
            }
            Event::Up { .. } => {
                self.clicks += 1;
                Handled::Yes
            }
            Event::Wheel { delta, phase, .. } => {
                match phase {
                    WheelPhase::None => {
                        self.wheel_dy += delta.y;
                    }
                    WheelPhase::MomentumBegan
                    | WheelPhase::Momentum
                    | WheelPhase::MomentumEnded => {
                        self.momentum_events += 1;
                    }
                    _ => {}
                }
                Handled::Yes
            }
            Event::Key {
                key,
                pressed: true,
                modifiers,
                text,
                ..
            } => {
                match key {
                    Key::Character('a') if modifiers.contains(Modifiers::SUPER) => {
                        self.cmd_a = true;
                    }
                    Key::Character(_) if !text.is_empty() => {
                        self.typed.push_str(text);
                    }
                    Key::Named(n) => {
                        self.named_keys.push((*n, *modifiers));
                    }
                    _ => {}
                }
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}

#[test]
fn harness_input_setup_resize_and_glyph_helpers_deliver_end_to_end() {
    let fonts = shared_font_library();
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
    let config = Config::default().with_text(TextConfig::new(Arc::clone(&fonts), declared));
    let tapped = Arc::new(Mutex::new(Tapped::default()));
    let mut child_id = None;
    let env = Env::PANEL
        .with_viewport(Viewport {
            width: 400,
            height: 300,
            scale: 1.0,
        })
        .with_background(Color::rgb(0x14, 0x16, 0x1a))
        .with_pixels();
    let mut harness = Harness::tapped_with_root(
        env,
        config,
        |cx| {
            let root = cx.root();
            let spec = MountSpec {
                flags: NodeFlags::POINTER | NodeFlags::FOCUSABLE | NodeFlags::SCROLLS_Y,
                ..MountSpec::new(NodeKind::new(7)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
            };
            child_id = Some(
                cx.mount(Some(root), At::End, spec, Recorder::new(Some(style)))
                    .expect("mount recorder"),
            );
        },
        tap(&tapped),
    );
    let node = child_id.expect("setup callback ran before frame 1");
    assert!(harness.start_glyphs(&fonts));
    assert!(harness.wait_for_glyphs(Duration::from_secs(5)));

    harness.pointer_click(50.0, 40.0);
    harness.wheel_lines(50.0, 40.0, 0.0, -2.0);
    harness.step();
    let after_lines = harness.body::<Recorder>(node).expect("recorder").wheel_dy;
    assert!(after_lines < -10.0, "wheel_lines delivered: {after_lines}");

    harness.wheel_pixels(50.0, 40.0, 0.0, -7.5);
    harness.step();
    let after_pixels = harness.body::<Recorder>(node).expect("recorder").wheel_dy;
    assert!(
        ((after_pixels - after_lines) + 7.5).abs() < 1e-3,
        "wheel_pixels delta: {}",
        after_pixels - after_lines
    );

    harness.wheel_sequence(1, 50.0, 40.0, &[(0.0, -5.0)], &[(0.0, -4.0), (0.0, -2.0)]);
    harness.key_text("Hi");
    harness.key_char('a', Modifiers::SUPER);
    harness.key_named(NamedKey::Tab, Modifiers::SHIFT);
    harness.step();

    let rec = harness.body::<Recorder>(node).expect("recorder mounted");
    assert_eq!(rec.clicks, 1);
    assert!(rec.momentum_events >= 2);
    assert_eq!(rec.typed, "Hi");
    assert!(rec.cmd_a);
    assert_eq!(rec.named_keys, vec![(NamedKey::Tab, Modifiers::SHIFT)]);

    harness.resize(640, 480);
    harness.step();
    assert_eq!(harness.core().viewport().width, 640);
    assert_eq!(harness.core().viewport().height, 480);

    harness.resize_logical(320.0, 240.0, 2.0);
    harness.step();
    assert_eq!(harness.core().viewport().width, 640);
    assert_eq!(harness.core().viewport().scale, 2.0);

    let drawn = tapped
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .drawn
        .clone();
    assert!(drawn.check_equivalent(&drawn).is_ok());
}

#[test]
fn drawn_check_equivalent_detects_mismatches() {
    let cap = DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: 16,
        runs: 32,
        edits: 16,
        ids: 32,
    };
    let mut d_a = FrameDelta::with_capacity(cap);
    d_a.write_palette(0, &[PaletteEntry::from_color(Color::rgb(10, 20, 30))])
        .expect("palette write");
    d_a.write_row(PropId::new(1, 1).expect("prop id"), RowLocal::default());
    let mut drawn_a = Drawn::default();
    let _ = drawn_a.apply(&d_a);
    let drawn_same = drawn_a.clone();
    assert!(drawn_a.check_equivalent(&drawn_same).is_ok());

    // Palette mismatch caught.
    let mut drawn_bad_pal = drawn_a.clone();
    drawn_bad_pal.palette[0] = PaletteEntry::from_color(Color::rgb(99, 20, 30));
    assert!(drawn_a.check_equivalent(&drawn_bad_pal).is_err());

    // Row mismatch caught.
    let mut drawn_bad_row = drawn_a.clone();
    drawn_bad_row
        .rows
        .insert(1, RowLocal::default().with_translation(12.0, -4.0));
    assert!(drawn_a.check_equivalent(&drawn_bad_row).is_err());

    // Segment count mismatch caught.
    let mut drawn_extra_seg = drawn_a.clone();
    drawn_extra_seg.segments.insert(
        0,
        kui_app::testing::Seg {
            id: SegmentId::new(0, 1).expect("seg id"),
            layer: kui_records::Layer::Base,
            root_row: kui_records::RowIndex::ZERO,
            key: 1,
            records: Vec::new(),
            bounds: Vec::new(),
        },
    );
    assert!(drawn_a.check_equivalent(&drawn_extra_seg).is_err());
}

/// Guards the viewport-before-setup order in `CoreWindow::new`: inside
/// `Harness::with_root`'s closure, `cx.viewport()`, `cx.scale()`, and
/// `cx.text_mut()` already match `Env` before frame 1 runs.
#[test]
fn with_root_sets_viewport_and_text_before_setup_closure_runs() {
    let fonts = shared_font_library();
    let mut declared = DeclaredStyles::new();
    let _ = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
    let config = Config::default().with_text(TextConfig::new(fonts, declared));
    let expected = Viewport {
        width: 720,
        height: 480,
        scale: 2.0,
    };
    let env = Env::PANEL.with_viewport(expected);
    let mut seen_viewport = None;
    let mut seen_scale = None;
    let mut seen_text = None;
    let harness = Harness::with_root(env, config, |cx| {
        seen_viewport = Some(cx.viewport());
        seen_scale = Some(cx.scale());
        seen_text = Some(cx.text_mut().is_some());
    });
    assert_eq!(seen_viewport, Some(expected));
    assert_eq!(seen_scale, Some(expected.scale));
    assert_eq!(seen_text, Some(true));
    assert_eq!(harness.core().viewport(), expected);
}
