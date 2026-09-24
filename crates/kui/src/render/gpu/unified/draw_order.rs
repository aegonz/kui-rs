//! Opaque-front-to-back / translucent-painters-order resolver.
//!
//! Pattern: Flutter Impeller's `DrawOrderResolver`
//! (`flutter/impeller/entity/draw_order_resolver.cc`).
//!
//! Within each clip layer:
//!
//! 1. Partition batches into opaque and translucent.
//! 2. Reverse the opaque batches (front-to-back), preserving order
//!    among themselves. They don't blend with each other so
//!    reordering is safe given the depth buffer.
//! 3. Emit opaque batches first. The depth buffer is populated
//!    front-to-back; later opaque fragments at the same `(x, y)` and
//!    same-or-lower depth are rejected by the `GreaterEqual` test.
//! 4. Emit translucent batches in submission order. They depth-test
//!    against the opaque-populated buffer (so opaque content occludes
//!    them) but don't write depth themselves, preserving blend
//!    correctness for stacked translucent surfaces.
//!
//! Clip layers (`BatchKind::ClipOpen` / `ClipKind::ClipClose` pairs)
//! resolve independently: the resolver recurses into each clip scope.
//! Markers themselves are emitted unchanged in their original
//! positions.
//!
//! Hard-barrier batches (`Singleton` = BackdropBlur / user `Shader`,
//! `BoundarySlice`, `EffectGroup`) are never reordered — emit-order is
//! load-bearing for their semantics (boundary replays and composites
//! draw via DepthNoop, BackdropBlur samples the framebuffer at its
//! dispatch position). `resolve_layer` splits each clip layer at every
//! barrier and resolves the runs between barriers independently
//! (audit E2): an opaque batch submitted after a barrier therefore
//! never hoists before it. Pre-E2 the resolver classified barriers as
//! translucent, which kept *their* order but let every later opaque
//! batch hoist across them — boundary content painted over opaque
//! content that should occlude it, and backdrop-blur copies baked
//! ghosts of hoisted content into the blur.

use super::batch_sort::{BatchKind, DrawBatch};

/// Reorder `batches` so that within each clip scope, opaque batches
/// are emitted front-to-back (reversed) and translucent batches retain
/// their painter-order positions.
///
/// `ClipOpen` and `ClipClose` markers anchor the scope boundaries.
/// Nested clip scopes recurse — each inner clip layer resolves
/// independently of its enclosing layer.
///
/// Pure function: returns a new vec. The original ordering and depth
/// assignments are preserved within each emitted batch; only the
/// inter-batch sequence shifts.
pub fn resolve_draw_order(batches: Vec<DrawBatch>) -> Vec<DrawBatch> {
    if batches.is_empty() {
        return batches;
    }
    let mut output = Vec::with_capacity(batches.len());
    resolve_subsequence(&batches, &mut output);
    output
}

/// Recursively walk `batches`, emitting clip-bounded sub-sranges
/// through `resolve_layer` and recursing into clip scopes.
fn resolve_subsequence(batches: &[DrawBatch], output: &mut Vec<DrawBatch>) {
    let mut i = 0;
    while i < batches.len() {
        match batches[i].kind {
            BatchKind::ClipOpen { depth, .. } => {
                // Emit the ClipOpen marker as-is; depth/clip metadata
                // are part of the batch's `kind` so cloning is enough.
                output.push(batches[i].clone());
                let close = find_matching_clip_close(batches, i, depth);
                // Recurse over the inner sub-sequence. The inner
                // sub-sequence may itself contain nested clip scopes —
                // each one gets resolved independently.
                resolve_subsequence(&batches[i + 1..close], output);
                output.push(batches[close].clone());
                i = close + 1;
            }
            _ => {
                // Run of non-clip batches at this level. End at the
                // next ClipOpen marker or end-of-input.
                let layer_end = batches[i..]
                    .iter()
                    .position(|b| matches!(b.kind, BatchKind::ClipOpen { .. }))
                    .map_or(batches.len(), |p| i + p);
                resolve_layer(&batches[i..layer_end], output);
                i = layer_end;
            }
        }
    }
}

/// Split `layer` at every hard-barrier batch and resolve each run
/// between barriers independently via [`resolve_run`]. Barriers are
/// emitted unchanged at their submission positions, so no batch — in
/// particular no opaque batch — ever crosses one (audit E2).
///
/// `layer` must not contain any `ClipOpen` / `ClipClose` markers —
/// the recursion in [`resolve_subsequence`] arranges this.
fn resolve_layer(layer: &[DrawBatch], output: &mut Vec<DrawBatch>) {
    let mut run_start = 0;
    for (i, batch) in layer.iter().enumerate() {
        if is_hard_barrier(&batch.kind) {
            resolve_run(&layer[run_start..i], output);
            output.push(batch.clone());
            run_start = i + 1;
        }
    }
    resolve_run(&layer[run_start..], output);
}

/// Hard-barrier predicate, mirroring the batcher's own barrier
/// semantics (`place_primitive`'s backward-search stops at these
/// kinds unconditionally): `Singleton` (BackdropBlur / user Shader),
/// `BoundarySlice`, and `EffectGroup`. `ClipOpen`/`ClipClose` are
/// also batcher barriers but never reach [`resolve_layer`] — the
/// outer recursion in [`resolve_subsequence`] brackets them.
fn is_hard_barrier(kind: &BatchKind) -> bool {
    matches!(
        kind,
        BatchKind::Singleton | BatchKind::BoundarySlice { .. } | BatchKind::EffectGroup { .. }
    )
}

/// Partition one barrier-free run into opaque (reversed front-to-back)
/// and translucent (painter's order) and emit into `output`.
fn resolve_run(run: &[DrawBatch], output: &mut Vec<DrawBatch>) {
    let mut opaque: Vec<DrawBatch> = Vec::new();
    let mut translucent: Vec<DrawBatch> = Vec::new();
    for batch in run {
        if batch.key.is_opaque {
            opaque.push(batch.clone());
        } else {
            translucent.push(batch.clone());
        }
    }
    // Reverse opaque order so the depth buffer gets populated
    // front-to-back. Same-pixel later opaque fragments are early-Z-
    // rejected by `GreaterEqual`.
    opaque.reverse();
    output.extend(opaque);
    output.extend(translucent);
}

/// Find the index of the `ClipClose` matching the `ClipOpen` at
/// `open_idx` with the same `depth`. Panics on imbalance — that's a
/// batcher bug and should never reach the resolver.
fn find_matching_clip_close(batches: &[DrawBatch], open_idx: usize, depth: usize) -> usize {
    for (i, b) in batches.iter().enumerate().skip(open_idx + 1) {
        if matches!(b.kind, BatchKind::ClipClose { depth: d } if d == depth) {
            return i;
        }
    }
    panic!(
        "ClipOpen at index {open_idx} (depth {depth}) has no matching ClipClose; \
         batch_sort produced an imbalanced clip-marker stream"
    );
}

#[cfg(test)]
mod tests {
    //! Phase B.5.4 — depth-buffer opaque reject reorder tests.
    //!
    //! Each test builds a `Vec<DrawBatch>` directly (bypassing the
    //! batcher) so we can examine the resolver's behaviour
    //! independently from the coalescer. The depth value in each
    //! batch's `depths[0]` slot is used as a fingerprint to identify
    //! which batch landed where in the output.

    use smallvec::SmallVec;

    use super::*;
    use crate::layout::Rect;
    use crate::render::gpu::unified::batch_sort::{
        BatchKey, BatchKind, ClipShape, DrawBatch, PipelineTier,
    };

    /// Build a non-clip-marker `DrawBatch` with an `is_opaque` flag
    /// and a single-primitive `depths[0]` set to `depth`. The
    /// primitive index is `0` for all of them — the resolver doesn't
    /// look at primitive content.
    fn batch(is_opaque: bool, depth: f32) -> DrawBatch {
        DrawBatch {
            key: BatchKey {
                pipeline: PipelineTier::Unified,
                texture: None,
                is_opaque,
            },
            primitives: SmallVec::from_slice(&[0]),
            depths: SmallVec::from_slice(&[depth]),
            union_bounds: Rect::ZERO,
            kind: BatchKind::Normal,
        }
    }

    fn opaque_at(depth: f32) -> DrawBatch {
        batch(true, depth)
    }

    fn translucent_at(depth: f32) -> DrawBatch {
        batch(false, depth)
    }

    fn clip_open(depth: usize) -> DrawBatch {
        DrawBatch {
            key: BatchKey {
                pipeline: PipelineTier::Unified,
                texture: None,
                is_opaque: false,
            },
            primitives: SmallVec::new(),
            depths: SmallVec::new(),
            union_bounds: Rect::ZERO,
            kind: BatchKind::ClipOpen {
                clip: ClipShape::Rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0)),
                depth,
            },
        }
    }

    fn clip_close(depth: usize) -> DrawBatch {
        DrawBatch {
            key: BatchKey {
                pipeline: PipelineTier::Unified,
                texture: None,
                is_opaque: false,
            },
            primitives: SmallVec::new(),
            depths: SmallVec::new(),
            union_bounds: Rect::ZERO,
            kind: BatchKind::ClipClose { depth },
        }
    }

    /// Pull each non-marker batch's `depths[0]` into a Vec for
    /// comparison against the expected emission order.
    fn depths(batches: &[DrawBatch]) -> Vec<f32> {
        batches
            .iter()
            .filter(|b| matches!(b.kind, BatchKind::Normal | BatchKind::Singleton))
            .map(|b| b.depths[0])
            .collect()
    }

    #[test]
    fn opaque_batches_are_reversed_within_a_clip_layer() {
        // O1 O2 O3 T1 → expected O3 O2 O1 T1.
        let input = vec![
            opaque_at(0.0),
            opaque_at(0.001),
            opaque_at(0.002),
            translucent_at(0.003),
        ];
        let resolved = resolve_draw_order(input);
        assert_eq!(depths(&resolved), vec![0.002, 0.001, 0.0, 0.003]);
    }

    #[test]
    fn translucent_batches_keep_painter_order() {
        // O1 T1 T2 T3 → expected O1 T1 T2 T3 (only one opaque, no
        // reordering between translucent batches).
        let input = vec![
            opaque_at(0.0),
            translucent_at(0.001),
            translucent_at(0.002),
            translucent_at(0.003),
        ];
        let resolved = resolve_draw_order(input);
        assert_eq!(depths(&resolved), vec![0.0, 0.001, 0.002, 0.003]);
    }

    #[test]
    fn pure_translucent_input_passes_through_unchanged() {
        // T1 T2 T3 → expected T1 T2 T3.
        let input = vec![
            translucent_at(0.0),
            translucent_at(0.001),
            translucent_at(0.002),
        ];
        let resolved = resolve_draw_order(input);
        assert_eq!(depths(&resolved), vec![0.0, 0.001, 0.002]);
    }

    #[test]
    fn pure_opaque_input_is_fully_reversed() {
        // O1 O2 O3 → expected O3 O2 O1.
        let input = vec![opaque_at(0.0), opaque_at(0.001), opaque_at(0.002)];
        let resolved = resolve_draw_order(input);
        assert_eq!(depths(&resolved), vec![0.002, 0.001, 0.0]);
    }

    #[test]
    fn empty_input_produces_empty_output() {
        let resolved = resolve_draw_order(vec![]);
        assert!(resolved.is_empty());
    }

    #[test]
    fn clip_layer_resolution_is_independent_from_outer_layer() {
        // Outer: O_outer1 O_outer2 [Clip O_inner1 O_inner2 ClipClose] T1
        // Expected:
        //   Outer opaques reversed: O_outer2 O_outer1
        //   ClipOpen
        //   Inner opaques reversed: O_inner2 O_inner1
        //   ClipClose
        //   T1 stays at the end
        let input = vec![
            opaque_at(0.0),
            opaque_at(0.001),
            clip_open(1),
            opaque_at(0.002),
            opaque_at(0.003),
            clip_close(1),
            translucent_at(0.004),
        ];
        let resolved = resolve_draw_order(input);
        // Strip out the markers; verify the order of non-markers.
        let observed: Vec<f32> = resolved
            .iter()
            .filter_map(|b| match b.kind {
                BatchKind::Normal | BatchKind::Singleton => Some(b.depths[0]),
                _ => None,
            })
            .collect();
        assert_eq!(observed, vec![0.001, 0.0, 0.003, 0.002, 0.004]);
        // Sanity: markers preserved exactly.
        let marker_positions: Vec<usize> = resolved
            .iter()
            .enumerate()
            .filter(|(_, b)| {
                matches!(
                    b.kind,
                    BatchKind::ClipOpen { .. } | BatchKind::ClipClose { .. }
                )
            })
            .map(|(i, _)| i)
            .collect();
        assert_eq!(marker_positions.len(), 2);
        // ClipOpen comes after the outer-layer opaques (2 batches),
        // ClipClose comes after the inner-layer opaques (2 batches).
        assert_eq!(marker_positions[0], 2);
        assert_eq!(marker_positions[1], 5);
    }

    #[test]
    fn nested_clips_each_resolve_their_own_layer() {
        // [Outer-Clip O_a1 O_a2 [Inner-Clip O_b1 O_b2 InnerClose] O_a3 OuterClose]
        // Expected after resolution:
        //   OuterOpen
        //   Outer-layer opaques reversed: O_a3 O_a2 O_a1
        //   InnerOpen
        //   Inner-layer opaques reversed: O_b2 O_b1
        //   InnerClose
        //   OuterClose
        //
        // Wait — but the order of opaques and the inner-clip marker
        // matters. In the input, O_a1 and O_a2 come before the
        // inner-clip; O_a3 comes after. Under painter's-order
        // semantics, O_a1, O_a2 paint *before* the inner-clip
        // contents, and O_a3 paints *after*. The resolver must not
        // reorder past the inner clip — the inner clip is a
        // boundary, just like the outer clip is.
        //
        // So the resolution within the outer clip must produce:
        //   [Outer-Clip
        //     [run before inner-clip: O_a1 O_a2 — resolve as a sub-layer
        //       → reversed = O_a2 O_a1]
        //     InnerOpen
        //     [inner-clip contents resolved: O_b2 O_b1]
        //     InnerClose
        //     [run after inner-clip: O_a3 — resolve as a sub-layer
        //       → just O_a3]
        //   OuterClose]
        //
        // Expected non-marker depth sequence: a2 a1 b2 b1 a3.
        let input = vec![
            clip_open(1),
            opaque_at(0.0),   // O_a1
            opaque_at(0.001), // O_a2
            clip_open(2),
            opaque_at(0.002), // O_b1
            opaque_at(0.003), // O_b2
            clip_close(2),
            opaque_at(0.004), // O_a3
            clip_close(1),
        ];
        let resolved = resolve_draw_order(input);
        let observed: Vec<f32> = resolved
            .iter()
            .filter_map(|b| match b.kind {
                BatchKind::Normal | BatchKind::Singleton => Some(b.depths[0]),
                _ => None,
            })
            .collect();
        assert_eq!(observed, vec![0.001, 0.0, 0.003, 0.002, 0.004]);
    }

    // ---------- Audit E2: hard barriers split the opaque partition ----------
    //
    // `BoundarySlice`, `EffectGroup`, and `Singleton` batches are hard
    // barriers in the batcher: nothing merges into or skips past them.
    // The resolver must honour the same contract — an opaque batch
    // submitted AFTER a barrier must not hoist BEFORE it. Boundary
    // replays draw via DepthNoop (`Always` compare), so a hoisted
    // opaque batch that should occlude the boundary gets painted over;
    // for BackdropBlur singletons, hoisted opaque content is already
    // in the framebuffer when the backdrop copy is taken and ghosts
    // into the blur.

    fn boundary_slice_marker() -> DrawBatch {
        DrawBatch {
            key: BatchKey {
                pipeline: PipelineTier::Unified,
                texture: None,
                is_opaque: false,
            },
            primitives: SmallVec::new(),
            depths: SmallVec::new(),
            union_bounds: Rect::ZERO,
            kind: BatchKind::BoundarySlice { boundary_idx: 0 },
        }
    }

    fn effect_group_marker() -> DrawBatch {
        DrawBatch {
            key: BatchKey {
                pipeline: PipelineTier::Unified,
                texture: None,
                is_opaque: false,
            },
            primitives: SmallVec::from_slice(&[0]),
            depths: SmallVec::new(),
            union_bounds: Rect::ZERO,
            kind: BatchKind::EffectGroup { prim_idx: 0 },
        }
    }

    fn singleton_marker() -> DrawBatch {
        DrawBatch {
            key: BatchKey {
                pipeline: PipelineTier::Backdrop,
                texture: None,
                is_opaque: false,
            },
            primitives: SmallVec::from_slice(&[0]),
            depths: SmallVec::new(),
            union_bounds: Rect::ZERO,
            kind: BatchKind::Singleton,
        }
    }

    /// Index of the first batch matching `pred`, or panic.
    fn position_where(batches: &[DrawBatch], pred: impl Fn(&DrawBatch) -> bool) -> usize {
        batches
            .iter()
            .position(pred)
            .expect("expected batch present in resolved output")
    }

    fn position_of_depth(batches: &[DrawBatch], depth: f32) -> usize {
        position_where(batches, |b| {
            matches!(b.kind, BatchKind::Normal) && b.depths.first() == Some(&depth)
        })
    }

    /// Shared body for the three barrier kinds: opaque submitted after
    /// the barrier must stay after it; opaque submitted before stays
    /// before.
    fn assert_opaque_does_not_cross(barrier: DrawBatch, is_barrier: fn(&BatchKind) -> bool) {
        let input = vec![opaque_at(0.001), barrier, opaque_at(0.002)];
        let resolved = resolve_draw_order(input);
        let barrier_pos = position_where(&resolved, |b| is_barrier(&b.kind));
        assert!(
            position_of_depth(&resolved, 0.002) > barrier_pos,
            "opaque batch submitted after the barrier must not hoist before it"
        );
        assert!(
            position_of_depth(&resolved, 0.001) < barrier_pos,
            "opaque batch submitted before the barrier must stay before it"
        );
    }

    #[test]
    fn opaque_batches_do_not_cross_boundary_slice_barriers() {
        assert_opaque_does_not_cross(boundary_slice_marker(), |k| {
            matches!(k, BatchKind::BoundarySlice { .. })
        });
    }

    #[test]
    fn opaque_batches_do_not_cross_effect_group_barriers() {
        assert_opaque_does_not_cross(effect_group_marker(), |k| {
            matches!(k, BatchKind::EffectGroup { .. })
        });
    }

    #[test]
    fn opaque_batches_do_not_cross_singleton_barriers() {
        assert_opaque_does_not_cross(singleton_marker(), |k| matches!(k, BatchKind::Singleton));
    }

    #[test]
    fn opaque_runs_between_barriers_still_reverse_within_their_run() {
        // O1 O2 | barrier | O3 O4 T1 → each run resolves independently:
        // run 1 reverses to O2 O1; run 2 reverses opaques to O4 O3 and
        // keeps T1 at the end. The barrier separates the runs.
        let input = vec![
            opaque_at(0.001),
            opaque_at(0.002),
            boundary_slice_marker(),
            opaque_at(0.003),
            opaque_at(0.004),
            translucent_at(0.005),
        ];
        let resolved = resolve_draw_order(input);
        let observed: Vec<f32> = resolved
            .iter()
            .filter(|b| matches!(b.kind, BatchKind::Normal))
            .map(|b| b.depths[0])
            .collect();
        assert_eq!(observed, vec![0.002, 0.001, 0.004, 0.003, 0.005]);
        let barrier_pos = position_where(&resolved, |b| {
            matches!(b.kind, BatchKind::BoundarySlice { .. })
        });
        assert_eq!(barrier_pos, 2, "barrier sits between the two resolved runs");
    }

    #[test]
    fn opaque_batches_do_not_cross_barriers_inside_nested_clips() {
        // [ClipOpen O_a1 barrier O_a2 ClipClose] — the clip layer
        // resolves independently, and the barrier splits it: O_a2 must
        // not hoist past the barrier even inside the clip scope.
        let input = vec![
            clip_open(1),
            opaque_at(0.001),
            boundary_slice_marker(),
            opaque_at(0.002),
            clip_close(1),
        ];
        let resolved = resolve_draw_order(input);
        let barrier_pos = position_where(&resolved, |b| {
            matches!(b.kind, BatchKind::BoundarySlice { .. })
        });
        assert!(
            position_of_depth(&resolved, 0.002) > barrier_pos,
            "opaque batch after a barrier inside a clip scope must stay after it"
        );
        assert!(
            position_of_depth(&resolved, 0.001) < barrier_pos,
            "opaque batch before a barrier inside a clip scope must stay before it"
        );
        // Clip markers still bracket the whole scope.
        let open_pos = position_where(&resolved, |b| matches!(b.kind, BatchKind::ClipOpen { .. }));
        let close_pos =
            position_where(&resolved, |b| matches!(b.kind, BatchKind::ClipClose { .. }));
        assert_eq!(open_pos, 0);
        assert_eq!(close_pos, resolved.len() - 1);
    }

    #[test]
    fn clip_markers_at_top_level_dont_reorder_content_inside() {
        // [Outer-Clip O1 T1 O2 OuterClose] → inside the clip, O1 and
        // O2 reverse to O2 O1, T1 stays at the end. Markers preserved.
        let input = vec![
            clip_open(1),
            opaque_at(0.0),
            translucent_at(0.001),
            opaque_at(0.002),
            clip_close(1),
        ];
        let resolved = resolve_draw_order(input);
        let observed: Vec<f32> = resolved
            .iter()
            .filter_map(|b| match b.kind {
                BatchKind::Normal | BatchKind::Singleton => Some(b.depths[0]),
                _ => None,
            })
            .collect();
        // Inside the clip: O2 O1 T1 (opaques reversed, translucent at end).
        assert_eq!(observed, vec![0.002, 0.0, 0.001]);
    }
}
