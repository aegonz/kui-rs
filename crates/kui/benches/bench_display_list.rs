//! Retained DisplayList replay benchmarks.
//!
//! These benchmarks make the DisplayList bridge directly targetable with:
//!
//! ```text
//! cargo perfcheck --filter display_list_replay
//! ```
//!
//! These microbenches pin the CPU cost shape of the retained buffer itself:
//! build cost, full primitive replay, and sparse damage replay through the
//! spatial index.
//! The `display_list_vs_primitives` group adds the direct A/B comparison:
//! flat primitive-stream scan/replay versus retained DisplayList replay.
//! The `display_list_surface_path` group adds the non-GPU preparation work
//! used by the production sparse retained-frame path.

use std::hint::black_box;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use kui::alloc_counter::SystemCountingAllocator;
use kui::damage::DamageRegion;
use kui::graphics::RetainedRenderScratch;
use kui::layout::Rect;
use kui::render::{
    DisplayList, DisplayListReplayScratch, Primitive, PrimitiveId, PropertyNodeRefs,
};
use kui::style::Color;

mod common;
use common::iter_custom_tracked;

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

const NS: [usize; 2] = [100, 1000];

fn make_rect_primitives(n: usize) -> Vec<Primitive> {
    (0..n)
        .map(|i| {
            let x = (i as f32) * 4.0;
            Primitive::filled_rect(Rect::from_xywh(x, 0.0, 3.0, 20.0), Color::WHITE)
        })
        .collect()
}

fn make_ids(n: usize) -> Vec<PrimitiveId> {
    (0..n).map(|i| PrimitiveId::root(i as u64)).collect()
}

fn make_property_refs(n: usize) -> Vec<PropertyNodeRefs> {
    vec![PropertyNodeRefs::ROOT; n]
}

fn make_display_list(n: usize) -> DisplayList {
    let primitives = make_rect_primitives(n);
    let ids = make_ids(n);
    let refs = make_property_refs(n);
    DisplayList::from_primitives(&primitives, &ids, &refs)
}

fn sparse_damage_rects(n: usize) -> [Rect; 2] {
    let midpoint_x = ((n / 2) as f32) * 4.0;
    [
        Rect::from_xywh(midpoint_x, 0.0, 40.0, 20.0),
        Rect::from_xywh(midpoint_x + 8.0, 0.0, 8.0, 20.0),
    ]
}

fn sparse_damage_region(n: usize) -> DamageRegion {
    let mut damage = DamageRegion::new();
    for rect in sparse_damage_rects(n) {
        damage.mark_rect(rect);
    }
    damage
}

fn replay_primitive_stream(primitives: &[Primitive]) -> Vec<Primitive> {
    primitives.to_vec()
}

fn replay_primitive_stream_for_damage(
    primitives: &[Primitive],
    damage_rects: &[Rect],
) -> Vec<Primitive> {
    if damage_rects.is_empty() {
        return Vec::new();
    }

    primitives
        .iter()
        .filter(|primitive| primitive_intersects_any_damage(primitive, damage_rects))
        .cloned()
        .collect()
}

fn primitive_intersects_any_damage(primitive: &Primitive, damage_rects: &[Rect]) -> bool {
    match primitive {
        Primitive::Rect(rect) => damage_rects
            .iter()
            .any(|damage| rects_intersect_inclusive(rect.bounds, *damage)),
        _ => true,
    }
}

fn rects_intersect_inclusive(a: Rect, b: Rect) -> bool {
    a.left() <= b.right() && a.right() >= b.left() && a.top() <= b.bottom() && a.bottom() >= b.top()
}

fn bench_display_list_replay(c: &mut Criterion) {
    let mut group = c.benchmark_group("display_list_replay");

    for &n in NS.iter() {
        group.bench_with_input(BenchmarkId::new("build_rects", n), &n, |b, &n| {
            let primitives = make_rect_primitives(n);
            let ids = make_ids(n);
            let refs = make_property_refs(n);
            iter_custom_tracked(b, &format!("display_list_replay/build_rects/{n}"), || {
                black_box(DisplayList::from_primitives(&primitives, &ids, &refs))
            });
        });

        group.bench_with_input(BenchmarkId::new("full_rects", n), &n, |b, &n| {
            let list = make_display_list(n);
            assert_eq!(list.len(), n);
            iter_custom_tracked(b, &format!("display_list_replay/full_rects/{n}"), || {
                black_box(list.replay())
            });
        });

        group.bench_with_input(BenchmarkId::new("sparse_rects", n), &n, |b, &n| {
            let list = make_display_list(n);
            let damage = sparse_damage_rects(n);
            let replayed = list.replay_intersecting_regions(&damage);
            assert!(
                !replayed.is_empty() && replayed.len() < n,
                "sparse damage should replay a strict primitive subset"
            );
            iter_custom_tracked(b, &format!("display_list_replay/sparse_rects/{n}"), || {
                black_box(list.replay_intersecting_regions(&damage))
            });
        });
    }

    group.finish();
}

fn bench_display_list_vs_primitives(c: &mut Criterion) {
    let mut group = c.benchmark_group("display_list_vs_primitives");

    for &n in NS.iter() {
        group.bench_with_input(BenchmarkId::new("primitive_full_rects", n), &n, |b, &n| {
            let primitives = make_rect_primitives(n);
            iter_custom_tracked(
                b,
                &format!("display_list_vs_primitives/primitive_full_rects/{n}"),
                || black_box(replay_primitive_stream(&primitives)),
            );
        });

        group.bench_with_input(
            BenchmarkId::new("display_list_full_rects", n),
            &n,
            |b, &n| {
                let primitives = make_rect_primitives(n);
                let list = make_display_list(n);
                assert_eq!(list.primitives(), primitives.as_slice());
                iter_custom_tracked(
                    b,
                    &format!("display_list_vs_primitives/display_list_full_rects/{n}"),
                    || black_box(list.replay()),
                );
            },
        );

        group.bench_with_input(
            BenchmarkId::new("primitive_sparse_rects", n),
            &n,
            |b, &n| {
                let primitives = make_rect_primitives(n);
                let damage = sparse_damage_rects(n);
                let replayed = replay_primitive_stream_for_damage(&primitives, &damage);
                assert!(
                    !replayed.is_empty() && replayed.len() < n,
                    "sparse damage should replay a strict primitive subset"
                );
                iter_custom_tracked(
                    b,
                    &format!("display_list_vs_primitives/primitive_sparse_rects/{n}"),
                    || black_box(replay_primitive_stream_for_damage(&primitives, &damage)),
                );
            },
        );

        group.bench_with_input(
            BenchmarkId::new("display_list_sparse_rects", n),
            &n,
            |b, &n| {
                let primitives = make_rect_primitives(n);
                let list = make_display_list(n);
                let damage = sparse_damage_rects(n);
                let primitive_replay = replay_primitive_stream_for_damage(&primitives, &damage);
                let display_list_replay = list.replay_intersecting_regions(&damage);
                assert_eq!(
                    display_list_replay, primitive_replay,
                    "DisplayList sparse replay must match primitive scan"
                );
                iter_custom_tracked(
                    b,
                    &format!("display_list_vs_primitives/display_list_sparse_rects/{n}"),
                    || black_box(list.replay_intersecting_regions(&damage)),
                );
            },
        );

        group.bench_with_input(
            BenchmarkId::new("display_list_sparse_rects_reuse", n),
            &n,
            |b, &n| {
                let primitives = make_rect_primitives(n);
                let list = make_display_list(n);
                let damage = sparse_damage_rects(n);
                let primitive_replay = replay_primitive_stream_for_damage(&primitives, &damage);
                let mut scratch = DisplayListReplayScratch::new();
                let display_list_replay =
                    list.replay_intersecting_regions_into(&damage, &mut scratch);
                assert_eq!(
                    display_list_replay, primitive_replay,
                    "DisplayList sparse replay must match primitive scan"
                );
                iter_custom_tracked(
                    b,
                    &format!("display_list_vs_primitives/display_list_sparse_rects_reuse/{n}"),
                    || {
                        let replayed = list.replay_intersecting_regions_into(&damage, &mut scratch);
                        black_box(replayed).len()
                    },
                );
            },
        );

        group.bench_with_input(
            BenchmarkId::new("display_list_sparse_rects_refs", n),
            &n,
            |b, &n| {
                let primitives = make_rect_primitives(n);
                let list = make_display_list(n);
                let damage = sparse_damage_rects(n);
                let primitive_replay = replay_primitive_stream_for_damage(&primitives, &damage);
                let mut scratch = DisplayListReplayScratch::new();
                let display_list_replay = list.replay_intersecting_refs_into(&damage, &mut scratch);
                assert_eq!(display_list_replay.len(), primitive_replay.len());
                for (actual, expected) in display_list_replay.primitives().zip(&primitive_replay) {
                    assert_eq!(actual, expected);
                }
                iter_custom_tracked(
                    b,
                    &format!("display_list_vs_primitives/display_list_sparse_rects_refs/{n}"),
                    || {
                        let replay = list.replay_intersecting_refs_into(&damage, &mut scratch);
                        let mut replayed_len = 0;
                        for primitive in replay.primitives() {
                            black_box(primitive);
                            replayed_len += 1;
                        }
                        black_box(replayed_len)
                    },
                );
            },
        );
    }

    group.finish();
}

fn bench_display_list_surface_path(c: &mut Criterion) {
    let mut group = c.benchmark_group("display_list_surface_path");

    for &n in NS.iter() {
        group.bench_with_input(
            BenchmarkId::new("sparse_damage_prep_refs", n),
            &n,
            |b, &n| {
                let list = make_display_list(n);
                let damage = sparse_damage_region(n);
                let mut replay_scratch = DisplayListReplayScratch::new();
                let mut retained_scratch = RetainedRenderScratch::new();
                let replay =
                    list.replay_intersecting_refs_into(damage.rects(), &mut replay_scratch);
                retained_scratch.prepare_sparse_damage(&damage, 2.0);
                assert!(
                    !replay.is_empty() && replay.len() < n,
                    "sparse damage should replay a strict primitive subset"
                );
                assert_eq!(
                    retained_scratch.physical_damage().len(),
                    damage.rects().len()
                );
                assert_eq!(
                    retained_scratch.clear_primitives().len(),
                    damage.rects().len()
                );

                iter_custom_tracked(
                    b,
                    &format!("display_list_surface_path/sparse_damage_prep_refs/{n}"),
                    || {
                        let replay =
                            list.replay_intersecting_refs_into(damage.rects(), &mut replay_scratch);
                        retained_scratch.prepare_sparse_damage(&damage, 2.0);
                        black_box(retained_scratch.physical_damage());
                        black_box(retained_scratch.clear_primitives());
                        let mut primitive_count = retained_scratch.clear_primitives().len();
                        for primitive in replay.primitives() {
                            black_box(primitive);
                            primitive_count += 1;
                        }
                        black_box(primitive_count)
                    },
                );
            },
        );
    }

    group.finish();
}

criterion_group!(
    benches,
    bench_display_list_replay,
    bench_display_list_vs_primitives,
    bench_display_list_surface_path
);
criterion_main!(benches);
