//! `PaintCx::icon`: an icon's em square on whole device pixels wherever it
//! is drawn, one raster key a size and weight, a run that holds its ink,
//! and what a window without the icon does.

use std::sync::{Arc, OnceLock};

use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, Config, MeasureCx, PaintCx, Phases, PlaceCx, Rd, TextConfig, lane};
use kui_core::slots::At;
use kui_records::{AA_PAD_PX, FrameDelta, GlyphRec, Paint, Run, SNAP_PAD_PX, flags};
use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY, TEST_ICONS};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterImage, SystemFonts, icon_em_px,
};
use kui_types::catalog::CatalogId;
use kui_types::icon::{IconId, IconSet, IconWeight};

/// The test set's face in two weights, and none in Bold.
static TWO: IconSet = IconSet {
    id: CatalogId::ICONS,
    name: "two weights",
    faces: [TEST_ICONS.faces[0], None, TEST_ICONS.faces[0]],
    codes: TEST_ICONS.codes,
    licence: TEST_ICONS.licence,
};

const SCALES: [f32; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];

fn fonts() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
        let builder = FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY);
        Arc::new(builder.icon_sets(&[&TEST_ICONS, &TWO]).build())
    }))
}

/// Icon `index` of the test set: a square, a triangle between pixels, a
/// square past the em, and one with no ink.
const fn test_icon(index: u16) -> IconId {
    IconId {
        set: CatalogId::TEST,
        index,
    }
}

/// One icon to draw.
#[derive(Clone, Copy)]
struct Draw {
    rect: [f32; 4],
    id: IconId,
    weight: IconWeight,
    px: f32,
}

const fn draw(id: IconId, px: f32) -> Draw {
    Draw {
        rect: [0.0, 0.0, 40.0, 40.0],
        id,
        weight: IconWeight::Regular,
        px,
    }
}

/// Draws its icons in order, and keeps what the verb returned.
struct Icons {
    draws: Vec<Draw>,
    drew: Vec<bool>,
}

impl Body for Icons {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0, 40.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.drew.clear();
        for at in &self.draws {
            let ink = Paint::slot(1);
            self.drew
                .push(cx.icon(at.rect, at.id, at.weight, at.px, ink));
        }
    }
}

fn spec() -> MountSpec {
    MountSpec {
        reserve: RecordReserve::NONE.glyph_run(4),
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
}

/// The key the frame assigned `glyph`'s slot.
fn key_of(delta: &FrameDelta, glyph: &GlyphRec) -> GlyphKey {
    let assigned = delta.slot_assignments();
    let assign = assigned.iter().find(|assign| assign.slot == glyph.slot);
    let bits = assign.expect("an assigned slot").key;
    GlyphKey::from_bits(bits.words()).expect("a glyph key")
}

fn window(config: Config, scale: f32) -> Phases {
    let mut phases = Phases::new(Config { nodes: 8, ..config }, || {}, ());
    phases.set_viewport(400, 200, scale);
    phases
}

fn with_icons(scale: f32) -> Phases {
    let text = TextConfig::new(fonts(), DeclaredStyles::new());
    window(Config::default().with_text(text), scale)
}

fn mount(phases: &mut Phases, draws: &[Draw]) -> NodeId {
    let root = phases.root();
    let icons = Icons {
        draws: draws.to_vec(),
        drew: Vec::new(),
    };
    phases
        .lease()
        .mount(Some(root), At::End, spec(), icons)
        .expect("mounts")
}

/// What a first frame of `draws` at `scale` drew: each glyph with its key,
/// the run's bounds, and what the verb returned.
struct Drawn {
    glyphs: Vec<(GlyphRec, GlyphKey)>,
    bounds: [f32; 4],
    drew: Vec<bool>,
}

fn drawn(scale: f32, draws: &[Draw]) -> Drawn {
    let mut phases = with_icons(scale);
    let node = mount(&mut phases, draws);
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    let drew = phases.body::<Icons>(node).expect("the body").drew.clone();
    assert_eq!(phases.recheck_paint(), [], "a second Paint draws the same");
    let mut segments = delta.segments().iter();
    let Some(segment) = segments.find(|segment| segment.id.index() == node.index()) else {
        return Drawn {
            glyphs: Vec::new(),
            bounds: [0.0; 4],
            drew,
        };
    };
    let [run] = delta.runs_of(segment) else {
        panic!("one run of glyphs");
    };
    assert_eq!(run.pad, AA_PAD_PX + SNAP_PAD_PX);
    assert_ne!(
        run.flags & Run::SLIM,
        0,
        "coverage alone: the plain pipeline"
    );
    let glyphs = delta.run_records::<GlyphRec>(run).expect("glyphs");
    Drawn {
        glyphs: glyphs
            .iter()
            .map(|glyph| (*glyph, key_of(&delta, glyph)))
            .collect(),
        bounds: run.bounds,
        drew,
    }
}

/// Wherever its place falls, an icon's glyph is on whole device pixels, its
/// em square centred to the pixel; and the key is the icon's, the size's
/// and the weight's alone, so a moved icon needs no new raster.
#[test]
fn an_icon_is_on_whole_pixels_with_one_key_wherever_it_is_drawn() {
    for scale in SCALES {
        for px in [12.0, 16.0, 20.0, 24.0] {
            let em = icon_em_px(px, scale);
            let icon = fonts()
                .icon(test_icon(1), IconWeight::Regular, em)
                .expect("held");
            let mut draws = Vec::new();
            for step in 0..16_u8 {
                let off = f32::from(step) * 0.17;
                let mut at = draw(test_icon(1), px);
                at.rect = [off, 2.0 * off, 31.0 + off, 27.0 + 3.0 * off];
                draws.push(at);
            }
            let seen = drawn(scale, &draws);
            assert_eq!(seen.glyphs.len(), draws.len());
            for ((glyph, key), at) in seen.glyphs.iter().zip(&draws) {
                assert_eq!(*key, icon.key, "{scale}x, {px} points in {:?}", at.rect);
                assert_ne!(glyph.flags() & flags::SNAP, 0);
                for axis in 0..2 {
                    let device = glyph.origin[axis] * scale;
                    assert!(
                        (device - device.round()).abs() < 1e-3,
                        "{scale}x: {device} is between pixels"
                    );
                    let corner = device.round() - icon.pen[axis] as f32;
                    let middle = (corner + f32::from(em) * 0.5) / scale;
                    let wanted = (at.rect[axis] + at.rect[axis + 2]) * 0.5;
                    assert!(
                        (middle - wanted).abs() * scale <= 0.501,
                        "{scale}x, {px} points: centred on {middle}, asked {wanted}"
                    );
                }
            }
        }
    }
}

/// Holds its children at one place.
struct Holder([f32; 2]);

impl Body for Holder {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.measure(id, Constraints::loose(Size::new(100.0, 100.0)));
            child = cx.next_sibling(id);
        }
        Size::new(100.0, 100.0)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        while let Some(id) = child {
            cx.place(id, self.0[0], self.0[1]);
            child = cx.next_sibling(id);
        }
    }
}

/// An icon whose segment is not a root, and so hangs from its parent's
/// row, is drawn from its node's place there, which lands on a whole device
/// pixel as text's does: on whole device pixels, centred in its rect from
/// that pixel, with the same key.
#[test]
fn an_icon_off_a_segment_root_is_drawn_from_its_place() {
    let rect = [0.0, 0.0, 31.0, 27.0];
    for scale in SCALES {
        for place in [[3.37_f32, 5.61], [0.13, 7.9]] {
            let mut phases = with_icons(scale);
            let root = phases.root();
            let holder = (phases.lease())
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::new(2)),
                    Holder(place),
                )
                .expect("mounts");
            let icons = Icons {
                draws: vec![Draw {
                    rect,
                    ..draw(test_icon(1), 16.0)
                }],
                drew: Vec::new(),
            };
            let icon_spec = MountSpec {
                reserve: RecordReserve::NONE.glyph_run(4),
                ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
                    overlay: false,
                    root: false,
                })
            };
            let node = (phases.lease())
                .mount(Some(holder), At::End, icon_spec, icons)
                .expect("mounts");
            let mut delta = FrameDelta::new();
            phases.frame(true, &mut delta);
            let mut segments = delta.segments().iter();
            let segment = segments
                .find(|segment| segment.id.index() == node.index())
                .expect("the icon's segment");
            let [run] = delta.runs_of(segment) else {
                panic!("one run of glyphs");
            };
            let [glyph] = delta.run_records::<GlyphRec>(run).expect("glyphs")[..] else {
                panic!("one glyph");
            };
            let em = icon_em_px(16.0, scale);
            let icon = fonts()
                .icon(test_icon(1), IconWeight::Regular, em)
                .expect("held");
            assert_eq!(key_of(&delta, &glyph), icon.key, "{scale}x at {place:?}");
            for axis in 0..2 {
                let device = glyph.origin[axis] * scale;
                assert!(
                    (device - device.round()).abs() < 1e-3,
                    "{scale}x at {place:?}: {device} is between pixels"
                );
                let corner = device.round() - icon.pen[axis] as f32;
                let middle = (corner + f32::from(em) * 0.5) / scale;
                let from = (place[axis] * scale).round() / scale;
                let wanted = from + (rect[axis] + rect[axis + 2]) * 0.5;
                assert!(
                    (middle - wanted).abs() * scale <= 0.501,
                    "{scale}x at {place:?}: centred on {middle}, asked {wanted}"
                );
            }
        }
    }
}

/// The pixels of an icon's raster are inside its run's bounds, so the cull
/// and a damaged strip never cut one: above its baseline, and past its em.
#[test]
fn a_run_holds_every_pixel_of_its_icon() {
    let library = fonts();
    let mut faces = library.raster_faces();
    let (mut raster, mut image) = (GlyphRasterizer::new(), RasterImage::new());
    for scale in SCALES {
        for index in 0..3 {
            for px in [12.0, 16.0, 24.0] {
                let seen = drawn(scale, &[draw(test_icon(index), px)]);
                let [(glyph, key)] = seen.glyphs[..] else {
                    panic!("one glyph");
                };
                assert!(
                    faces
                        .rasterize(key, &mut raster, &mut image)
                        .expect("an outline")
                );
                let ([w, h], [x, y]) = (image.size(), image.offset());
                assert!(w > 0 && h > 0, "ink");
                let origin = glyph.origin.map(|at| (at * scale).round());
                let ink = [
                    origin[0] + x as f32,
                    origin[1] + y as f32,
                    origin[0] + x as f32 + w as f32,
                    origin[1] + y as f32 + h as f32,
                ];
                let bounds = seen.bounds.map(|at| (at * scale).round());
                assert!(
                    bounds[0] <= ink[0]
                        && bounds[1] <= ink[1]
                        && bounds[2] >= ink[2]
                        && bounds[3] >= ink[3],
                    "{scale}x, icon {index} at {px}: {ink:?} past {bounds:?}"
                );
            }
        }
    }
}

/// A weight is its own face. What the set lacks, a weight or an icon,
/// draws nothing and says so; so does a size that is none. An icon with no
/// ink is drawn as nothing.
#[test]
fn the_verb_says_whether_the_set_has_the_icon() {
    let icon = |index| IconId {
        set: CatalogId::ICONS,
        index,
    };
    let weigh = |weight| Draw {
        weight,
        ..draw(icon(0), 16.0)
    };
    let seen = drawn(
        2.0,
        &[
            weigh(IconWeight::Regular),
            weigh(IconWeight::Fill),
            weigh(IconWeight::Bold),
            draw(icon(4), 16.0),
            draw(icon(0), 0.0),
            draw(icon(0), -4.0),
            draw(icon(0), f32::NAN),
            draw(icon(3), 16.0),
        ],
    );
    assert_eq!(
        seen.drew,
        [true, true, false, false, false, false, false, true]
    );
    let [(_, regular), (_, fill)] = seen.glyphs[..] else {
        panic!("{} glyphs", seen.glyphs.len());
    };
    assert_ne!(regular, fill);
}

/// Draws another icon at each Paint.
struct Restless(u16);

impl Body for Restless {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(40.0, 40.0)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let at = draw(test_icon(self.0 % 3), 16.0);
        self.0 += 1;
        let _ = cx.icon(at.rect, at.id, at.weight, at.px, Paint::slot(1));
    }
}

/// A recheck's Paint reads the glyph slots and takes none, so a check
/// leaves nothing for the next frame to raster.
#[test]
fn a_recheck_takes_no_glyph_slot() {
    let mut phases = with_icons(2.0);
    let root = phases.root();
    let node = phases
        .lease()
        .mount(Some(root), At::End, spec(), Restless(0))
        .expect("mounts");
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    assert_eq!(delta.slot_assignments().len(), 1);
    assert_eq!(phases.recheck_paint(), [node]);
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(delta.slot_assignments().len(), 0);
}

/// An icon of a set the window's library lacks.
const STRANGER: IconId = IconId {
    set: CatalogId::theme(3),
    index: 0,
};

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "whose set the window's font library lacks")]
fn an_unknown_set_panics_in_debug() {
    let _ = drawn(1.0, &[draw(STRANGER, 16.0)]);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "no text engine")]
fn a_window_with_no_text_panics_in_debug() {
    let mut phases = window(Config::default(), 1.0);
    let _ = mount(&mut phases, &[draw(test_icon(0), 16.0)]);
    phases.frame(true, &mut FrameDelta::new());
}

#[cfg(not(debug_assertions))]
#[test]
fn a_window_without_the_set_or_text_counts_and_draws_nothing() {
    for (mut phases, id) in [
        (with_icons(1.0), STRANGER),
        (window(Config::default(), 1.0), test_icon(0)),
    ] {
        let node = mount(&mut phases, &[draw(id, 16.0)]);
        phases.frame(true, &mut FrameDelta::new());
        assert_eq!(phases.body::<Icons>(node).expect("the body").drew, [false]);
        assert_eq!(phases.textless_paints(), 1);
        let _ = phases.recheck_paint();
        assert_eq!(phases.textless_paints(), 1, "a recheck counts nothing");
    }
}
