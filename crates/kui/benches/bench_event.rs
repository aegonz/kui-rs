//! Event-dispatch subsystem benchmarks.
//!
//! Carved out of the original monolithic `reconciliation.rs` plus new
//! pointer-routing and keyboard-dispatch scenarios on composite trees.

use criterion::{Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::component::{EventTimestamp, InputEvent};
use kui::input::{Key, KeyboardEvent, Modifiers, NamedKey, PhysicalKey};
use kui::layout::Size;
use kui::style::Color;
use kui::{AnyView, AutoFocus, ForEach, RectView, ViewFactory};

mod common;
use common::{build_view_container, iter_custom_tracked, nest_vstack};

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

/// Deep hit-test recursion.
///
/// Fires `MouseMoved` events at deeply nested coordinates so the container's
/// hit-test descends `depth` levels.
fn bench_hit_test_deep_path(c: &mut Criterion) {
    let mut group = c.benchmark_group("hit_test_deep_path");

    group.bench_function("vstack_depth_10", |b| {
        let view_factory: ViewFactory = Box::new(|| {
            nest_vstack(
                10,
                Box::new(RectView::new().fill(Color::RED).size(40.0, 40.0)),
            )
        });
        let (_runtime, mut container) = build_view_container(view_factory, Size::new(400.0, 400.0));

        let mut x: f32 = 4.0;

        iter_custom_tracked(b, "hit_test_deep_path/vstack_depth_10", || {
            x = if x > 36.0 { 4.0 } else { x + 0.1 };
            container.handle_input(InputEvent::MouseMoved {
                x,
                y: 8.0,
                timestamp: EventTimestamp::now(),
            })
        });
    });

    group.finish();
}

/// Pointer routing across a wide composite tree.
///
/// 50 sibling `RectView`s in a single `VStack`. Routes `MouseMoved` to a
/// y-coordinate that walks through every row, exercising the dispatcher's
/// hit-test path on a real sibling list rather than a single deep chain.
fn bench_pointer_routing_composite(c: &mut Criterion) {
    let mut group = c.benchmark_group("pointer_routing");

    group.bench_function("vstack_50_rows", |b| {
        let view_factory: ViewFactory = Box::new(|| {
            let items: Vec<u32> = (0..50).collect();
            Box::new(ForEach::new(
                items,
                |&id| id,
                |&id| {
                    RectView::new()
                        .fill(if id % 2 == 0 { Color::RED } else { Color::BLUE })
                        .size(380.0, 12.0)
                },
            )) as Box<dyn AnyView>
        });
        let (_runtime, mut container) = build_view_container(view_factory, Size::new(400.0, 800.0));

        let mut y: f32 = 0.0;

        iter_custom_tracked(b, "pointer_routing/vstack_50_rows", || {
            // Walk through every row band; 50 rows × ~13 px stride = ~650.
            y = if y >= 640.0 { 0.0 } else { y + 13.0 };
            container.handle_input(InputEvent::MouseMoved {
                x: 100.0,
                y,
                timestamp: EventTimestamp::now(),
            })
        });
    });

    group.finish();
}

/// Keyboard dispatch through the focus chain.
///
/// Wraps the root in `AutoFocus` so a single focusable element exists on
/// mount, then sends a stream of `KeyPressed` events. Measures the cost
/// of the dispatcher's focus-chain walk per event.
fn bench_keyboard_dispatch(c: &mut Criterion) {
    let mut group = c.benchmark_group("keyboard_dispatch");

    group.bench_function("autofocus_root", |b| {
        let view_factory: ViewFactory = Box::new(|| {
            Box::new(AutoFocus::new(
                RectView::new().fill(Color::RED).size(200.0, 100.0),
                true,
            )) as Box<dyn AnyView>
        });
        let (_runtime, mut container) = build_view_container(view_factory, Size::new(400.0, 400.0));

        // Warm up: pump one input so the focus chain has settled.
        container.handle_input(InputEvent::MouseMoved {
            x: 100.0,
            y: 50.0,
            timestamp: EventTimestamp::now(),
        });

        iter_custom_tracked(b, "keyboard_dispatch/autofocus_root", || {
            container.handle_input(InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Named(NamedKey::ArrowDown),
                    physical_key: PhysicalKey::Unidentified,
                    modifiers: Modifiers::default(),
                    repeat: false,
                    text: None,
                },
                timestamp: EventTimestamp::now(),
            })
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_hit_test_deep_path,
    bench_pointer_routing_composite,
    bench_keyboard_dispatch,
);

criterion_main!(benches);
