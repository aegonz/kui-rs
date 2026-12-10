//! Soft Rubber's resting keys on the neumorphic grid
//! (`neumorphic_keys/1k/{static,tick}`).
//!
//! 1,000 Neutral keys at rest under [`THEME`], on `neumorphic/1k`'s grid
//! (`card_rects`), each recorded as kui-widgets' feel interpreter records
//! it: its two outer shadows, its gradient face, and its two inner shadows,
//! which mirror each other, as one mirrored pair (4 quads a key). The
//! layers pair by the interpreter's own rule ([`mirrored_pair`]), so a
//! build with pairing switched off there draws the inner shadows as two
//! records (5 a key): the pair against two records, at a neumorphic key's
//! density, is what the scenes measure. A test holds a key's records to
//! the ones the window's phases record for a resting Neutral key.

use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, Layer as Plane, Paint, PaletteEntry, QuadRec, RowIndex,
    SegmentHeader, SegmentId, flags,
};
use kui_render::WindowConfig;
use kui_theme_rubber::THEME;
use kui_widgets::feel::{Fill, Finish, Layer, Part, State, mirrored_pair};
use kui_widgets::theme::Token;

use super::SceneGrid;
use super::neumorphic::{CARDS, REWRITES, card_rects};
use super::quads::{self, Phase, SCALE};

/// The tokens a resting Neutral key paints with, by palette slot.
const TOKENS: [Token; 5] = [
    Token::ShadowDrop,
    Token::KeyLift,
    Token::KeyFaceHi,
    Token::KeyFaceLo,
    Token::KeyShade,
];

/// The most quads a key draws: its five layers, unpaired. Both builds of
/// the A/B size their windows by it, so they differ only in the records.
const MOST_PER_KEY: usize = 5;

/// 1,000 resting Soft Rubber Neutral keys in 1,000 segments.
pub struct NeumorphicKeys {
    /// Every key's records, key after key.
    quads: Vec<QuadRec>,
    per_key: usize,
    frame: u64,
}

impl NeumorphicKeys {
    /// The 1,000 keys, recorded once.
    ///
    /// # Panics
    ///
    /// When the theme's resting Neutral key draws a layer the scene does not
    /// record (a ring or a flat face) or a border.
    #[must_use]
    pub fn new() -> Self {
        let mut quads = Vec::with_capacity(CARDS * MOST_PER_KEY);
        for rect in card_rects() {
            key_quads(rect, &mut quads);
        }
        let per_key = quads.len() / CARDS;
        assert_eq!(quads.len(), per_key * CARDS, "every key draws alike");
        Self {
            quads,
            per_key,
            frame: 0,
        }
    }

    fn write_key(&self, delta: &mut FrameDelta, idx: usize) {
        let header = SegmentHeader {
            id: SegmentId::new(idx as u32, 0).expect("small id"),
            layer: Plane::Base,
            root_row: RowIndex::ZERO,
            order_key: idx as u64 * 16,
            clip_group: 0,
        };
        let mut seg = delta.begin_segment(header);
        seg.push(&self.quads[idx * self.per_key..(idx + 1) * self.per_key]);
        seg.finish();
    }
}

impl Default for NeumorphicKeys {
    fn default() -> Self {
        Self::new()
    }
}

/// `token`'s slot in [`palette`].
fn slot(token: Token) -> Paint {
    let at = TOKENS
        .iter()
        .position(|&t| t == token)
        .expect("a token the resting Neutral key paints with");
    Paint::slot(at as u16)
}

/// [`TOKENS`]' colours under the theme's scheme, as its install writes them
/// (each translucent one solved against its backdrop).
fn palette() -> [PaletteEntry; TOKENS.len()] {
    let chrome = THEME.scheme().entries();
    TOKENS.map(|token| chrome[token as usize])
}

/// Push the records a resting Neutral key draws with its face at `rect` (in
/// points), in the order and form `kui_widgets::feel::paint_part` records
/// them through kui-core's paint verbs, its colours by [`slot`].
fn key_quads(rect: [f32; 4], out: &mut Vec<QuadRec>) {
    let recipe = THEME.feel().recipe(Part::KEY, Finish::Neutral);
    let st = recipe.look(State::Idle);
    assert_eq!(
        st.border,
        Token::Clear,
        "a resting Neutral key draws no border"
    );
    let radii = recipe.radius.packed();
    let [x0, y0, x1, y1] = rect;
    let row = RowIndex::ZERO;
    let layers = st.layers;
    let mut idx = 0;
    while idx < layers.len() {
        if let Some((shade, mirror)) = mirrored_pair(layers, idx) {
            let pair = QuadRec::inset_shadow_pair_of(
                rect,
                slot(shade.token()),
                slot(mirror),
                &shade.shape(),
                row,
            );
            out.push(pair.with_quad_radii(radii).with_common_flags(flags::SNAP));
            idx += 2;
            continue;
        }
        let quad = match layers[idx] {
            Layer::Outer(shade) => {
                let [dx, dy] = shade.shape().offset();
                let moved = [x0 + dx, y0 + dy, x1 + dx, y1 + dy];
                QuadRec::shadow_of(moved, slot(shade.token()), &shade.shape(), row)
                    .with_quad_radii(radii)
            }
            Layer::Face(Fill::Gradient { angle, from, to }) => QuadRec::new(rect, slot(from), row)
                .with_quad_radii(radii)
                .with_gradient_angle(slot(to), angle)
                .with_common_flags(flags::SNAP),
            Layer::Inner(shade) => {
                QuadRec::inset_shadow_of(rect, slot(shade.token()), &shade.shape(), row)
                    .with_quad_radii(radii)
                    .with_common_flags(flags::SNAP)
            }
            other => panic!("the scene records no {other:?} for a resting Neutral key"),
        };
        out.push(quad);
        idx += 1;
    }
}

/// The neumorphic keys' family.
pub const FAMILY: &str = "neumorphic_keys";

impl SceneGrid for NeumorphicKeys {
    fn family(&self) -> &'static str {
        FAMILY
    }

    fn size_name(&self) -> &'static str {
        "1k"
    }

    fn records(&self) -> usize {
        self.quads.len()
    }

    fn config(&self) -> WindowConfig {
        WindowConfig {
            max_quads: ((CARDS * MOST_PER_KEY) as u32).next_power_of_two(),
            max_lines: 1024,
            max_glyphs: 1024,
            max_rows: 1024,
            max_segments: (CARDS as u32).next_power_of_two(),
            scale: SCALE,
            ..WindowConfig::default()
        }
    }

    fn full(&self) -> FrameDelta {
        let mut delta = FrameDelta::with_capacity(DeltaCapacity {
            arena_bytes: self.records() * size_of::<QuadRec>() + 4096,
            segments: CARDS + 16,
            runs: CARDS + 16,
            edits: 16,
            ids: 16,
        });
        delta.flags = DeltaFlags::FULL;
        quads::write_root_and_palette(&mut delta, &palette());
        for idx in 0..CARDS {
            self.write_key(&mut delta, idx);
        }
        delta
    }

    /// The tick records 100 keys again, unchanged: the apply and encode of
    /// their records (4 a key paired, 5 unpaired).
    fn next(&mut self, phase: Phase, delta: &mut FrameDelta) {
        delta.reset();
        if phase == Phase::Static {
            return;
        }
        self.frame += 1;
        let start = ((self.frame as usize) * REWRITES) % CARDS;
        for k in 0..REWRITES {
            self.write_key(delta, (start + k) % CARDS);
        }
    }

    fn phases(&self) -> &'static [Phase] {
        &[Phase::Static, Phase::Tick]
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use kui_records::{KindId, QuadVariant};
    use kui_widgets::ab::ScrollKeysLoad;

    use super::*;
    use crate::scenes::quads::TARGET;

    /// The quads of `delta`'s segment `write`, in order.
    fn segment_quads(delta: &FrameDelta, write: &kui_records::SegmentWrite) -> Vec<QuadRec> {
        delta
            .runs_of(write)
            .iter()
            .filter(|run| run.kind == KindId::Quad)
            .filter_map(|run| delta.run_records::<QuadRec>(run))
            .flatten()
            .copied()
            .collect()
    }

    /// 4,000 quads in 1,000 segments, each key's inner shadows one pair,
    /// and a tick rewrites 100 keys whole.
    #[test]
    fn neumorphic_keys_draw_4k_quads_with_1k_pairs() {
        let mut keys = NeumorphicKeys::new();
        assert_eq!(keys.records(), 4_000);
        let full = keys.full();
        assert_eq!(full.segments().len(), CARDS);
        let all: Vec<QuadRec> = full
            .segments()
            .iter()
            .flat_map(|write| segment_quads(&full, write))
            .collect();
        assert_eq!(all.len(), 4_000);
        let count = |f: fn(&QuadRec) -> bool| all.iter().filter(|q| f(q)).count();
        assert_eq!(count(QuadRec::is_inset_pair), 1_000);
        assert_eq!(count(QuadRec::is_gradient), 1_000);
        assert_eq!(count(|q| q.variant() == Some(QuadVariant::Shadow)), 2_000);
        let mut tick = FrameDelta::new();
        keys.next(Phase::Tick, &mut tick);
        assert_eq!(tick.segments().len(), REWRITES);
        let rewritten: usize = tick
            .segments()
            .iter()
            .map(|write| segment_quads(&tick, write).len())
            .sum();
        assert_eq!(rewritten, 4 * REWRITES);
        keys.next(Phase::Static, &mut tick);
        assert!(tick.segments().is_empty());
    }

    /// A key's records are the ones the window's phases record for a
    /// resting Neutral key under the theme (the scroll board's): the same
    /// variants, rects, radii, flags, shadows and colours, the colours
    /// through each one's palette.
    #[test]
    fn a_key_is_recorded_as_the_window_records_it() {
        let load = ScrollKeysLoad::with_theme(100, TARGET.0, TARGET.1, SCALE, THEME);
        let mut delta = FrameDelta::new();
        load.replay(&mut delta);
        let mut board = BTreeMap::new();
        for write in delta.palette_writes() {
            for (i, entry) in delta.palette_entries(write).iter().enumerate() {
                board.insert(write.first + i as u32, *entry);
            }
        }
        let theirs = delta
            .segments()
            .iter()
            .map(|write| segment_quads(&delta, write))
            .find(|quads| quads.iter().any(QuadRec::is_inset_pair))
            .expect("a resting Neutral key, its inner shadows paired");
        let face = theirs
            .iter()
            .find(|q| q.is_gradient())
            .expect("its face")
            .rect;
        let mut mine = Vec::new();
        key_quads(face, &mut mine);
        assert_eq!(mine.len(), theirs.len(), "{mine:?} against {theirs:?}");

        let ours = palette();
        let colour = |paint: Option<Paint>, own: bool| -> Option<[f32; 4]> {
            let rgba = match paint? {
                Paint::Palette { slot, alpha } => {
                    let entry = if own {
                        ours[slot as usize]
                    } else {
                        board[&u32::from(slot)]
                    };
                    entry.rgba.map(|c| c * f32::from(alpha) / 255.0)
                }
                Paint::Literal(color) => PaletteEntry::from_color(color).rgba,
            };
            Some(rgba)
        };
        let same = |a: Option<[f32; 4]>, b: Option<[f32; 4]>| match (a, b) {
            (Some(a), Some(b)) => a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3),
            (a, b) => a.is_none() && b.is_none(),
        };
        for (i, (m, t)) in mine.iter().zip(&theirs).enumerate() {
            assert_eq!(m.variant(), t.variant(), "record {i}'s variant");
            assert_eq!(m.rect, t.rect, "record {i}'s rect");
            assert_eq!(m.radii_f32(), t.radii_f32(), "record {i}'s radii");
            assert_eq!(m.flags(), t.flags(), "record {i}'s flags");
            let (ours, board) = (colour(m.fill_paint(), true), colour(t.fill_paint(), false));
            assert!(
                same(ours, board),
                "record {i}'s colour: {ours:?} against {board:?}"
            );
            if m.variant() == Some(QuadVariant::Rect) {
                assert_eq!(m.gradient_angle_turn(), t.gradient_angle_turn());
                assert!(same(
                    colour(m.gradient_end_paint(), true),
                    colour(t.gradient_end_paint(), false)
                ));
            } else {
                assert_eq!(m.shadow_params(), t.shadow_params(), "record {i}'s shadow");
                if m.variant() == Some(QuadVariant::InsetShadow) {
                    assert_eq!(m.inset_offset(), t.inset_offset(), "record {i}'s offset");
                    assert!(
                        same(
                            colour(m.mirror_paint(), true),
                            colour(t.mirror_paint(), false)
                        ),
                        "record {i}'s mirrored colour"
                    );
                }
            }
        }
    }
}
