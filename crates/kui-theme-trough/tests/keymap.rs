//! Cross-theme verification for `MT-31` (`Keymap` & `Legend`) under both
//! `TROUGH` (`kui-theme-trough`) and `RUBBER` (`kui-theme-rubber`), across dark
//! and light schemes (`MACHINED_DARK`, `CERAMIC_FIELD`, `DARK_TITANIUM`):
//! - Renders `Keymap` inside a `Clip` panel overlay AND `Legend` as an inline
//!   strip using `Part::HINT` keycaps.
//! - Zero colour literals (`LIT0 | LIT1 | QUAD_AUX_LITERAL == 0`) in every
//!   `(feel, scheme)` combination.
//! - `State::Disabled` interlock look is distinct from `State::Idle` under both
//!   `TROUGH` and `RUBBER`.
//! - `TROUGH` (`r = 5 pt`) vs `RUBBER` (`r = 4 pt`) keycap geometry differs as
//!   defined by each feel's `Part::HINT` recipe.
//! - `incremental == fresh` across feel switches, dark/light scheme switches,
//!   row state changes, and `Shift` modifier switches.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::input::Modifiers;
use kui_core::layout::{Size, SizedBox};
use kui_core::phase::{Config, Lease, Phases, StateId, TextConfig};
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphKeyBits, GlyphRec, Paint, Paint32, QuadRec, Record, RowIndex,
    RowKind, SlotRef, flags,
};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextStyle};
use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON as RUBBER_PERSIMMON, RUBBER};
use kui_theme_trough::{CERAMIC_FIELD, MACHINED_DARK, PERSIMMON, TROUGH};
use kui_widgets::{
    Component, Elevation, Feel, InlineText, Keymap, KeymapRow, KeymapState, Legend, ModText,
    Palette, Root, Scheme, Theme, Tone, Ui,
};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    let sets = [
        kui_theme_trough::TROUGH_GLYPHS.sets(),
        kui_theme_rubber::RUBBER_GLYPHS.sets(),
    ];
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans_with(&sets.concat()))))
}

fn text_config() -> (Config, StyleId, StyleId) {
    let mut declared = DeclaredStyles::new();
    let key_style = declared.declare(&TextStyle::default().font_size(11.0).single_line());
    let label_style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, key_style, label_style)
}

kui_core::state! {
    struct DeskModel {
        mods: Local<Modifiers>,
        #[cells(sheet_label_at)]
        sheet_labels: [Local<ModText<32>>; 4],
        #[cells(sheet_state_at)]
        sheet_states: [Local<KeymapState>; 4],
        #[cells(leg_label_at)]
        leg_labels: [Local<InlineText<32>>; 3],
        #[cells(leg_alt_at)]
        leg_alts: [Local<InlineText<32>>; 3],
        #[cells(leg_state_at)]
        leg_states: [Local<KeymapState>; 3],
    }
}

#[derive(PartialEq)]
struct DeskScreen {
    st: StateId<DeskModel>,
    key_style: StyleId,
    label_style: StyleId,
}

impl Component for DeskScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let sheet_rows = [
            KeymapRow::of(
                "B",
                DeskModel::sheet_label_at(self.st, 0),
                DeskModel::sheet_state_at(self.st, 0),
            ),
            KeymapRow::of(
                "S",
                DeskModel::sheet_label_at(self.st, 1),
                DeskModel::sheet_state_at(self.st, 1),
            ),
            KeymapRow::of(
                "X",
                DeskModel::sheet_label_at(self.st, 2),
                DeskModel::sheet_state_at(self.st, 2),
            ),
            KeymapRow::of(
                "Esc",
                DeskModel::sheet_label_at(self.st, 3),
                DeskModel::sheet_state_at(self.st, 3),
            ),
        ];
        let leg_items = [
            KeymapRow::of(
                "B",
                DeskModel::leg_label_at(self.st, 0),
                DeskModel::leg_state_at(self.st, 0),
            )
            .on_shift_with_key("⇧B", DeskModel::leg_alt_at(self.st, 0)),
            KeymapRow::of(
                "S",
                DeskModel::leg_label_at(self.st, 1),
                DeskModel::leg_state_at(self.st, 1),
            )
            .on_shift(DeskModel::leg_alt_at(self.st, 1)),
            KeymapRow::of(
                "?",
                DeskModel::leg_label_at(self.st, 2),
                DeskModel::leg_state_at(self.st, 2),
            ),
        ];

        ui.column().gap(10.0).show(|ui| {
            // `?` Keymap overlay inside a clipped surface + Clip panel.
            ui.sized(SizedBox::fixed(Size::new(300.0, 160.0)))
                .show(|ui| {
                    ui.surface(Elevation::Raised).clipped().show(|ui| {
                        ui.clip().show(|ui| {
                            ui.add(
                                Keymap::new(&sheet_rows, self.key_style, self.label_style)
                                    .modifiers(DeskModel::mods(self.st))
                                    .key_chars(3)
                                    .label_chars(18),
                            );
                        });
                    });
                });
            // Inline legend strip (HT §2.3).
            ui.add(
                Legend::new(&leg_items, self.key_style, self.label_style)
                    .modifiers(DeskModel::mods(self.st))
                    .label_chars(14),
            );
        });
    }
}

#[derive(Debug, PartialEq)]
struct SemanticGlyph {
    origin: [f32; 2],
    key: Option<GlyphKey>,
    color: Paint32,
    row: u32,
    flags: u32,
}

#[derive(Debug, PartialEq)]
struct SceneSnapshot {
    quads: Vec<QuadRec>,
    glyphs: Vec<SemanticGlyph>,
}

fn snapshot_scene(phases: &Phases) -> SceneSnapshot {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let mut slot_map: BTreeMap<u32, (u8, GlyphKeyBits)> = BTreeMap::new();
    for assign in delta.slot_assignments() {
        slot_map.insert(assign.slot.index(), (assign.slot.generation(), assign.key));
    }
    let resolve = |slot: SlotRef| -> Option<GlyphKey> {
        let &(gen_id, bits) = slot_map.get(&slot.index())?;
        (gen_id == slot.generation() && gen_id != 0)
            .then(|| GlyphKey::from_bits(bits.words()).expect("valid glyph key"))
    };
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                quads.extend_from_slice(qs);
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                for g in gs {
                    glyphs.push(SemanticGlyph {
                        origin: g.origin,
                        key: resolve(g.slot),
                        color: g.color(),
                        row: g.row(),
                        flags: g.flags(),
                    });
                }
            }
        }
    }
    SceneSnapshot { quads, glyphs }
}

fn assert_zero_literals(snap: &SceneSnapshot, label: &str) {
    assert!(
        !snap.quads.is_empty(),
        "{label}: expected keycap/surface quads"
    );
    assert!(
        !snap.glyphs.is_empty(),
        "{label}: expected keycap/label glyphs"
    );
    for q in &snap.quads {
        assert_eq!(
            q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
            0,
            "{label}: literal colour in QuadRec: {q:?}"
        );
    }
    for g in &snap.glyphs {
        assert_eq!(
            g.flags & flags::LIT0,
            0,
            "{label}: literal colour in GlyphRec: {g:?}"
        );
    }
}

fn insert_desk_state(
    lease: &mut Lease<'_>,
    mods: Modifiers,
    states: [KeymapState; 4],
) -> StateId<DeskModel> {
    lease.insert_state(|cx| DeskModel {
        mods: cx.local(mods),
        sheet_labels: [
            cx.local(ModText::<32>::new("Save Draft").shift("Save Copy")),
            cx.local(ModText::<32>::new("Send Now").shift("Send Later")),
            cx.local(ModText::<32>::new("Cancel All")),
            cx.local(ModText::<32>::new("Close Sheet")),
        ],
        sheet_states: states.map(|s| cx.local(s)),
        leg_labels: [
            cx.local(InlineText::<32>::from_str_truncating("Save Draft")),
            cx.local(InlineText::<32>::from_str_truncating("Send Now")),
            cx.local(InlineText::<32>::from_str_truncating("Keymap")),
        ],
        leg_alts: [
            cx.local(InlineText::<32>::from_str_truncating("Save Copy")),
            cx.local(InlineText::<32>::from_str_truncating("Send Later")),
            cx.local(InlineText::<32>::from_str_truncating("")),
        ],
        leg_states: [
            cx.local(states[0]),
            cx.local(states[1]),
            cx.local(KeymapState::READY),
        ],
    })
}

fn build_fresh(
    scheme: &Scheme,
    palette: &Palette,
    feel: &'static Feel,
    mods: Modifiers,
    states: [KeymapState; 4],
) -> (Phases, SceneSnapshot) {
    let (cfg, key_style, label_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(640, 260, 1.0);
    let st = insert_desk_state(&mut unrooted.lease(), mods, states);
    let mut phases = unrooted.root(Root::new(DeskScreen {
        st,
        key_style,
        label_style,
    }));
    {
        let mut lease = phases.lease();
        let themes = Theme::new(*scheme, *palette, feel).install(&mut lease);
        assert!(Root::<DeskScreen>::set_look(&mut lease, themes.look()));
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    let frame = phases.frame(true, &mut delta);
    assert_eq!(frame.deferred, 0);
    assert!(
        delta
            .rows()
            .iter()
            .any(|w| w.row.kind == RowKind::Clip as u32),
        "Clip panel overlay must emit RowKind::Clip"
    );
    let snap = snapshot_scene(&phases);
    (phases, snap)
}

#[test]
fn keymap_and_legend_draw_hint_keycaps_under_trough_and_rubber_dark_and_light() {
    let base_states = [
        KeymapState::READY.with_tone(Tone::Positive),
        KeymapState::READY.with_tone(Tone::Negative),
        KeymapState::DISABLED,
        KeymapState::ACTIVE,
    ];
    let all_ready = [KeymapState::READY; 4];

    let combos: [(&str, Scheme, Palette, &'static Feel, f32); 4] = [
        ("TROUGH dark", MACHINED_DARK, PERSIMMON, &TROUGH, 5.0),
        ("TROUGH light", CERAMIC_FIELD, PERSIMMON, &TROUGH, 5.0),
        ("RUBBER dark", DARK_TITANIUM, RUBBER_PERSIMMON, &RUBBER, 4.0),
        (
            "RUBBER light",
            CERAMIC_FIELD,
            RUBBER_PERSIMMON,
            &RUBBER,
            4.0,
        ),
    ];

    for (name, scheme, palette, feel, expected_hint_radius) in combos {
        let (_, snap_mixed) = build_fresh(&scheme, &palette, feel, Modifiers::NONE, base_states);
        assert_zero_literals(&snap_mixed, name);

        // Verify Part::HINT keycap quads carry the active feel's corner radius (TROUGH 5.0 vs RUBBER 4.0).
        let expected_radii = QuadRec::new([0.0; 4], Paint::slot(0), RowIndex::ZERO)
            .with_radii([expected_hint_radius; 4])
            .radii;
        let hint_radius_quads = snap_mixed
            .quads
            .iter()
            .filter(|q| q.radii == expected_radii)
            .count();
        assert!(
            hint_radius_quads >= 7,
            "{name}: expected >= 7 Part::HINT quads at radius {expected_hint_radius}, got {hint_radius_quads}"
        );

        // Verify Disabled state produces distinct records from all-Ready under this feel/scheme.
        let (_, snap_ready) = build_fresh(&scheme, &palette, feel, Modifiers::NONE, all_ready);
        assert_ne!(
            snap_mixed.quads, snap_ready.quads,
            "{name}: Disabled row must change Part::HINT keycap quads"
        );
        assert_ne!(
            snap_mixed.glyphs, snap_ready.glyphs,
            "{name}: Active/Disabled/toned rows must change glyph paints"
        );
    }
}

#[test]
fn incremental_equals_fresh_across_rubber_trough_dark_light_shift_and_state_switches() {
    let states_a = [
        KeymapState::READY.with_tone(Tone::Positive),
        KeymapState::READY.with_tone(Tone::Negative),
        KeymapState::READY,
        KeymapState::READY,
    ];
    let states_b = [
        KeymapState::ACTIVE.with_tone(Tone::Positive),
        KeymapState::DISABLED,
        KeymapState::BLOCKED,
        KeymapState::READY,
    ];

    let (cfg, key_style, label_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(640, 260, 1.0);
    let st = insert_desk_state(&mut unrooted.lease(), Modifiers::NONE, states_a);
    let mut inc = unrooted.root(Root::new(DeskScreen {
        st,
        key_style,
        label_style,
    }));

    let themes = {
        let mut lease = inc.lease();
        let t = Theme::new(DARK_TITANIUM, RUBBER_PERSIMMON, &RUBBER).install(&mut lease);
        assert!(Root::<DeskScreen>::set_look(&mut lease, t.look()));
        t
    };
    let trough_feel = themes.add_feel(&mut inc.lease(), &TROUGH);
    let machined_dark = themes.add_scheme(&mut inc.lease(), MACHINED_DARK);
    let ceramic_light = themes.add_scheme(&mut inc.lease(), CERAMIC_FIELD);

    let mut delta = FrameDelta::with_capacity(CAP);
    assert_eq!(inc.frame(true, &mut delta).deferred, 0);

    // 1. Switch RUBBER dark -> TROUGH dark + hold Shift + mutate row states.
    themes.set_feel(&mut inc.lease(), trough_feel);
    themes.set_scheme(&mut inc.lease(), machined_dark);
    inc.lease().update(st, |m, marks| {
        m.mods.set(marks, Modifiers::SHIFT);
        for (cell, next) in m.sheet_states.iter_mut().zip(states_b) {
            cell.set(marks, next);
        }
        m.leg_states[0].set(marks, states_b[0]);
        m.leg_states[1].set(marks, states_b[1]);
    });
    delta.reset();
    assert_eq!(inc.frame(false, &mut delta).deferred, 0);
    let (_, fresh_trough_dark) = build_fresh(
        &MACHINED_DARK,
        &PERSIMMON,
        &TROUGH,
        Modifiers::SHIFT,
        states_b,
    );
    let snap_inc_1 = snapshot_scene(&inc);
    assert_zero_literals(&snap_inc_1, "inc TROUGH dark + Shift");
    assert_eq!(
        snap_inc_1, fresh_trough_dark,
        "incremental RUBBER dark -> TROUGH dark + Shift must equal fresh"
    );

    // 2. Switch TROUGH dark -> TROUGH light (CERAMIC_FIELD) and release Shift.
    themes.set_scheme(&mut inc.lease(), ceramic_light);
    inc.lease().update(st, |m, marks| {
        m.mods.set(marks, Modifiers::NONE);
    });
    delta.reset();
    assert_eq!(inc.frame(false, &mut delta).deferred, 0);
    let (_, fresh_trough_light) = build_fresh(
        &CERAMIC_FIELD,
        &PERSIMMON,
        &TROUGH,
        Modifiers::NONE,
        states_b,
    );
    let snap_inc_2 = snapshot_scene(&inc);
    assert_zero_literals(&snap_inc_2, "inc TROUGH light");
    assert_eq!(
        snap_inc_2, fresh_trough_light,
        "incremental TROUGH dark -> TROUGH light must equal fresh"
    );

    // 3. Switch back to RUBBER light (CERAMIC_FIELD) with Shift held.
    let rubber_feel = themes.add_feel(&mut inc.lease(), &RUBBER);
    themes.set_feel(&mut inc.lease(), rubber_feel);
    inc.lease().update(st, |m, marks| {
        m.mods.set(marks, Modifiers::SHIFT);
    });
    delta.reset();
    assert_eq!(inc.frame(false, &mut delta).deferred, 0);
    let (_, fresh_rubber_light) = build_fresh(
        &CERAMIC_FIELD,
        &RUBBER_PERSIMMON,
        &RUBBER,
        Modifiers::SHIFT,
        states_b,
    );
    let snap_inc_3 = snapshot_scene(&inc);
    assert_zero_literals(&snap_inc_3, "inc RUBBER light + Shift");
    assert_eq!(
        snap_inc_3, fresh_rubber_light,
        "incremental TROUGH light -> RUBBER light + Shift must equal fresh"
    );
}
