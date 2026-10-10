//! Per-buffer upload cache that elides byte-identical
//! `Queue::write_buffer` calls.
//!
//! Phase 2's boundary geometry cache means ~96 % of the vertex/index
//! data produced by `tessellate_primitives` in cached
//! `RepaintBoundary` mode is byte-identical to the previous frame's
//! data (the replay path reconstructs the same bytes). The monolithic
//! upload at `unified.rs` still re-uploads the full buffer every frame
//! — costing ~2 ms / frame of `Queue::write_buffer` time at heavy
//! scale. This module stashes the last-uploaded byte payload per
//! buffer and short-circuits the `write_buffer` when the new bytes are
//! byte-equal.
//!
//! A wgpu `Buffer`'s contents survive across frames as long as the
//! `Buffer` itself is not replaced. `ensure_*_capacity` in
//! `buffer_pool.rs` invalidates the matching cache slot on
//! replacement so the next upload is forced through.

/// Cached byte payload from the most recent `write_buffer` call for
/// each engine-managed GPU buffer.
///
/// Slots are addressed as named fields rather than through an enum
/// because each call site already knows statically which buffer it is
/// uploading, and a free-field layout lets `buffer_pool::ensure_*`
/// invalidate exactly the slot whose buffer it just replaced without
/// extra indirection.
#[derive(Default, Debug)]
pub(super) struct UploadCache {
    /// Bytes mirroring the last write to `uniform_buffer`.
    pub(super) uniforms: Vec<u8>,
    /// Bytes mirroring the last write to `line_aa_uniform_buffer`.
    pub(super) line_aa_uniforms: Vec<u8>,
    /// Bytes mirroring the last write to `vertex_buffer`.
    pub(super) vertices: Vec<u8>,
    /// Bytes mirroring the last write to `rounded_rect_vertex_buffer`.
    pub(super) rounded_rect_vertices: Vec<u8>,
    /// Bytes mirroring the last write to `line_aa_vertex_buffer`.
    pub(super) line_aa_vertices: Vec<u8>,
    /// Bytes mirroring the last write to `path_aa_vertex_buffer`.
    pub(super) path_aa_vertices: Vec<u8>,
    /// Bytes mirroring the last write to `index_buffer`.
    pub(super) indices: Vec<u8>,
    /// Cumulative count of skipped writes since renderer creation.
    pub(super) skips: u64,
    /// Cumulative count of forwarded writes since renderer creation.
    pub(super) writes: u64,
}

/// Decision returned by [`UploadCache::slot_delta`].
#[derive(Debug, PartialEq)]
pub(super) enum UploadDelta {
    /// Bytes are identical — skip the `write_buffer` call entirely.
    Skip,
    /// Nothing of the payload is known to be in the buffer: the buffer was
    /// replaced, or the payload is of another length than the last one and
    /// differs from it within its first word. Upload the full slice.
    Full,
    /// The buffer holds the payload up to `offset`; upload `len` bytes
    /// from there. For a payload as long as the last one that is the
    /// sub-range that encloses the bytes that changed; for one of another
    /// length it runs from the first byte that differs to the payload's
    /// end.
    ///
    /// `offset` is 4-byte aligned (down) and `offset + len` is 4-byte
    /// aligned (up), clamped to `new_bytes.len()`.
    Range { offset: usize, len: usize },
}

impl UploadCache {
    /// Return `true` when `new_bytes` is byte-equal to the bytes
    /// already stashed in `slot`, signalling that the caller can skip
    /// its `write_buffer`. Returns `false` after updating `slot` to
    /// mirror `new_bytes`, signalling that the caller must do the
    /// `write_buffer`.
    ///
    /// Designed as an associated function on `Vec<u8>` rather than a
    /// method on `UploadCache` so callers can read one field of
    /// `UploadCache` while writing the renderer's other fields
    /// (notably `self.queue`) without aliasing.
    pub(super) fn slot_skips(slot: &mut Vec<u8>, new_bytes: &[u8]) -> bool {
        if slot.as_slice() == new_bytes {
            return true;
        }
        slot.clear();
        slot.extend_from_slice(new_bytes);
        false
    }

    /// Compute the minimal upload action for a vertex/index buffer slot.
    ///
    /// - Identical bytes → `Skip`.
    /// - Same length, non-empty slot, differs → `Range` with 4-byte-aligned
    ///   bounds enclosing the dirty bytes; slot updated to mirror `new_bytes`.
    /// - Another length, non-empty slot → what the two have in common from
    ///   their start is in the buffer already. All of `new_bytes` → `Skip`,
    ///   and the slot is cut to it. Otherwise `Range` from the 4-byte word
    ///   of the first byte that differs to the end of `new_bytes`, or `Full`
    ///   when that is the first word; slot updated. A frame's geometry
    ///   changes length when a boundary slice enters or leaves its buffers
    ///   (it is replayed from retained geometry, or is tessellated again):
    ///   what stands before the slice stays where it was, and only what
    ///   follows it has moved.
    /// - Empty slot → `Full`; slot updated.
    pub(super) fn slot_delta(slot: &mut Vec<u8>, new_bytes: &[u8]) -> UploadDelta {
        if slot.as_slice() == new_bytes {
            return UploadDelta::Skip;
        }
        if !slot.is_empty() && slot.len() == new_bytes.len() {
            // The Range write needs a 4-byte-aligned offset and size; the clamp
            // below preserves alignment only when the payload length is itself a
            // multiple of 4. Vertex/index payloads (cast from #[repr(C)] structs
            // sized in multiples of 4) always are.
            debug_assert_eq!(
                new_bytes.len() % 4,
                0,
                "slot_delta range payloads must be 4-byte aligned for write_buffer"
            );
            let first = slot
                .iter()
                .zip(new_bytes.iter())
                .position(|(a, b)| a != b)
                .expect("unequal slices of equal length must differ somewhere");
            let last = slot
                .iter()
                .zip(new_bytes.iter())
                .rposition(|(a, b)| a != b)
                .expect("unequal slices of equal length must differ somewhere");
            let offset = first & !3;
            let end = (((last + 1) + 3) & !3).min(new_bytes.len());
            let len = end - offset;
            slot.copy_from_slice(new_bytes);
            return UploadDelta::Range { offset, len };
        }
        let shared = common_prefix_len(slot, new_bytes);
        if shared == new_bytes.len() {
            slot.truncate(shared);
            return UploadDelta::Skip;
        }
        let offset = shared & !3;
        slot.truncate(offset);
        slot.extend_from_slice(&new_bytes[offset..]);
        if offset == 0 {
            return UploadDelta::Full;
        }
        // As above: the write's size is 4-byte aligned when the payload's
        // length is.
        debug_assert_eq!(
            new_bytes.len() % 4,
            0,
            "slot_delta range payloads must be 4-byte aligned for write_buffer"
        );
        UploadDelta::Range {
            offset,
            len: new_bytes.len() - offset,
        }
    }
}

/// How many bytes `a` and `b` have in common from their start.
///
/// Whole chunks are compared as slices, which is a `memcmp`; only the chunk
/// that holds the first difference is walked byte by byte.
fn common_prefix_len(a: &[u8], b: &[u8]) -> usize {
    const CHUNK: usize = 1024;
    let len = a.len().min(b.len());
    let (a, b) = (&a[..len], &b[..len]);
    let whole_chunks = a
        .chunks(CHUNK)
        .zip(b.chunks(CHUNK))
        .take_while(|(a, b)| a == b)
        .count();
    let start = (whole_chunks * CHUNK).min(len);
    start
        + a[start..]
            .iter()
            .zip(&b[start..])
            .take_while(|(a, b)| a == b)
            .count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_skips_returns_true_for_byte_equal_payload() {
        let mut slot = vec![1_u8, 2, 3, 4];
        assert!(UploadCache::slot_skips(&mut slot, &[1, 2, 3, 4]));
        assert_eq!(slot, vec![1, 2, 3, 4], "slot must be untouched on a hit");
    }

    #[test]
    fn slot_skips_returns_false_and_updates_on_mismatch() {
        let mut slot = vec![1_u8, 2, 3, 4];
        assert!(!UploadCache::slot_skips(&mut slot, &[9, 9, 9]));
        assert_eq!(
            slot,
            vec![9, 9, 9],
            "slot must hold the new bytes on a miss"
        );
    }

    #[test]
    fn slot_skips_handles_empty_slot_and_empty_bytes() {
        let mut slot: Vec<u8> = Vec::new();
        assert!(
            UploadCache::slot_skips(&mut slot, &[]),
            "empty == empty must be a hit"
        );
        assert!(slot.is_empty());
    }

    #[test]
    fn slot_skips_treats_empty_vs_nonempty_as_miss() {
        let mut slot: Vec<u8> = Vec::new();
        assert!(!UploadCache::slot_skips(&mut slot, &[1, 2, 3]));
        assert_eq!(slot, vec![1, 2, 3]);
    }

    #[test]
    fn slot_skips_treats_length_change_as_miss() {
        let mut slot = vec![1_u8, 2, 3, 4];
        assert!(!UploadCache::slot_skips(&mut slot, &[1, 2, 3]));
        assert_eq!(slot, vec![1, 2, 3]);
    }

    #[test]
    fn default_cache_starts_empty() {
        let cache = UploadCache::default();
        assert!(cache.uniforms.is_empty());
        assert!(cache.vertices.is_empty());
        assert!(cache.indices.is_empty());
        assert_eq!(cache.skips, 0);
        assert_eq!(cache.writes, 0);
    }

    // ── slot_delta tests ────────────────────────────────────────────────

    #[test]
    fn slot_delta_identical_returns_skip_slot_unchanged() {
        let mut slot = vec![1_u8, 2, 3, 4, 5, 6, 7, 8];
        let result = UploadCache::slot_delta(&mut slot, &[1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(result, UploadDelta::Skip);
        assert_eq!(slot, vec![1, 2, 3, 4, 5, 6, 7, 8], "slot must be untouched");
    }

    #[test]
    fn slot_delta_one_byte_changed_middle_returns_aligned_range() {
        // 16-byte slot; byte 5 changes. first=5, last=5.
        // offset = 5 & !3 = 4; end = (6+3)&!3 = 8; len = 4.
        let mut slot = vec![0_u8; 16];
        let mut new_bytes = vec![0_u8; 16];
        new_bytes[5] = 0xFF;
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(result, UploadDelta::Range { offset: 4, len: 4 });
        assert_eq!(slot, new_bytes, "slot must mirror new_bytes after range");
    }

    #[test]
    fn slot_delta_changes_near_both_ends_spans_full_aligned_range() {
        // 16-byte slot; bytes 1 and 13 change.
        // first=1, last=13; offset=0, end=(14+3)&!3=16; len=16.
        let mut slot = vec![0_u8; 16];
        let mut new_bytes = vec![0_u8; 16];
        new_bytes[1] = 0xAA;
        new_bytes[13] = 0xBB;
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(result, UploadDelta::Range { offset: 0, len: 16 });
        assert_eq!(slot, new_bytes);
    }

    // ── slot_delta: a payload of another length ─────────────────────────

    /// `words` 4-byte words, each holding its own place in `tag`'s series.
    fn words(tag: u8, words: std::ops::Range<u8>) -> Vec<u8> {
        words.flat_map(|word| [tag, word, tag, word]).collect()
    }

    #[test]
    fn slot_delta_different_length_and_start_returns_full_and_updates_slot() {
        let mut slot = vec![1_u8, 2, 3, 4];
        let new_bytes = [9_u8, 8, 7, 6, 5, 4, 3, 2];
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(result, UploadDelta::Full);
        assert_eq!(slot, new_bytes);
    }

    /// A payload that lost its end: the buffer holds all of it already.
    #[test]
    fn slot_delta_shorter_payload_with_the_same_start_skips_and_shortens_the_slot() {
        let old = words(1, 0..6);
        let mut slot = old.clone();
        let result = UploadCache::slot_delta(&mut slot, &old[..16]);
        assert_eq!(result, UploadDelta::Skip);
        assert_eq!(slot, old[..16]);
    }

    /// A payload that grew at its end: only what was appended is new.
    #[test]
    fn slot_delta_longer_payload_with_the_same_start_uploads_what_was_appended() {
        let new_bytes = words(1, 0..6);
        let mut slot = new_bytes[..8].to_vec();
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(result, UploadDelta::Range { offset: 8, len: 16 });
        assert_eq!(slot, new_bytes);
    }

    /// A payload with a part taken out of its middle, as a frame's vertex
    /// buffer is once a boundary slice is replayed from retained geometry:
    /// what stood before the part is in the buffer already, and what
    /// stood after it has moved up.
    #[test]
    fn slot_delta_payload_with_a_part_taken_out_uploads_from_there_to_its_end() {
        let (before, part, after) = (words(1, 0..5), words(2, 0..3), words(3, 0..4));
        let mut slot = [before.clone(), part, after.clone()].concat();
        let new_bytes = [before, after].concat();
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(
            result,
            UploadDelta::Range {
                offset: 20,
                len: 16
            }
        );
        assert_eq!(slot, new_bytes);
    }

    /// The same with a part put in: what follows it has moved down.
    #[test]
    fn slot_delta_payload_with_a_part_put_in_uploads_from_there_to_its_end() {
        let (before, part, after) = (words(1, 0..5), words(2, 0..3), words(3, 0..4));
        let mut slot = [before.clone(), after.clone()].concat();
        let new_bytes = [before, part, after].concat();
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(
            result,
            UploadDelta::Range {
                offset: 20,
                len: 28
            }
        );
        assert_eq!(slot, new_bytes);
    }

    /// The upload starts on the 4-byte word that holds the first byte
    /// that differs, also when that byte is not the word's first.
    #[test]
    fn slot_delta_other_length_range_starts_on_a_whole_word() {
        let mut slot = vec![0_u8; 16];
        let mut new_bytes = vec![0_u8; 12];
        new_bytes[6] = 0xFF;
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(result, UploadDelta::Range { offset: 4, len: 8 });
        assert_eq!(slot, new_bytes);
    }

    /// The first difference is found wherever it lies in a large payload:
    /// at its start, in its middle, on its last word, and nowhere.
    #[test]
    fn slot_delta_other_length_finds_the_first_difference_in_a_large_payload() {
        let old: Vec<u8> = (0..40_000_u32).map(|i| (i * 31 % 251) as u8).collect();
        for first_difference in [0, 4, 1_020, 1_024, 4_100, 20_000, 35_996] {
            let mut new_bytes = old[..36_000].to_vec();
            new_bytes[first_difference + 3] ^= 0x80;
            let mut slot = old.clone();
            let result = UploadCache::slot_delta(&mut slot, &new_bytes);
            let expected = if first_difference == 0 {
                UploadDelta::Full
            } else {
                UploadDelta::Range {
                    offset: first_difference,
                    len: 36_000 - first_difference,
                }
            };
            assert_eq!(result, expected, "first difference at {first_difference}");
            assert_eq!(slot, new_bytes, "first difference at {first_difference}");
        }
        let mut slot = old.clone();
        let result = UploadCache::slot_delta(&mut slot, &old[..36_000]);
        assert_eq!(result, UploadDelta::Skip);
        assert_eq!(slot, old[..36_000]);
    }

    #[test]
    fn slot_delta_empty_slot_nonempty_new_returns_full() {
        let mut slot: Vec<u8> = Vec::new();
        let new_bytes = [1_u8, 2, 3, 4];
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        assert_eq!(result, UploadDelta::Full);
        assert_eq!(slot, new_bytes);
    }

    #[test]
    fn slot_delta_range_is_4_byte_aligned() {
        // 12-byte slot; only byte 6 changes.
        // first=6, last=6; offset=4, end=(7+3)&!3=8; len=4.
        let mut slot = vec![0_u8; 12];
        let mut new_bytes = vec![0_u8; 12];
        new_bytes[6] = 0x01;
        let result = UploadCache::slot_delta(&mut slot, &new_bytes);
        if let UploadDelta::Range { offset, len } = result {
            assert_eq!(offset % 4, 0, "offset must be 4-byte aligned");
            assert_eq!((offset + len) % 4, 0, "offset+len must be 4-byte aligned");
            assert!(
                offset + len <= new_bytes.len(),
                "range must not exceed buffer"
            );
            assert!(
                offset <= 6 && 6 < offset + len,
                "changed byte must be in range"
            );
        } else {
            panic!("expected Range, got {:?}", result);
        }
    }

    #[test]
    fn repeated_writes_round_trip_through_slot_skips() {
        let mut cache = UploadCache::default();
        let payload_a = [1_u8, 2, 3];
        let payload_b = [9_u8, 9, 9, 9];

        // First write — miss.
        if !UploadCache::slot_skips(&mut cache.vertices, &payload_a) {
            cache.writes += 1;
        } else {
            cache.skips += 1;
        }
        // Second identical write — hit.
        if !UploadCache::slot_skips(&mut cache.vertices, &payload_a) {
            cache.writes += 1;
        } else {
            cache.skips += 1;
        }
        // Third write with different payload — miss.
        if !UploadCache::slot_skips(&mut cache.vertices, &payload_b) {
            cache.writes += 1;
        } else {
            cache.skips += 1;
        }
        // Fourth write identical to third — hit.
        if !UploadCache::slot_skips(&mut cache.vertices, &payload_b) {
            cache.writes += 1;
        } else {
            cache.skips += 1;
        }

        assert_eq!(cache.writes, 2);
        assert_eq!(cache.skips, 2);
        assert_eq!(cache.vertices, payload_b);
    }
}
