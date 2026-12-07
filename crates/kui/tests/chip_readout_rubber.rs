//! `MT-22a` `RUBBER` theme + `MotionMode::Off` integration proof (`RD:664-674`,
//! `RD:1022`):
//! - `Chip` and `Led` under `RUBBER` draw exact `RUBBER` layer counts across
//!   all 6 `Tone`s, use the face recipe's tuned `*Ink` on toned faces and
//!   `tone.ink()` on `Plain`/`Muted`, and stay steady (`0` wakes / `0` idle
//!   renders).
//! - `Readout` refusal under `RUBBER` + `MotionMode::Off` shows `State::Refused`
//!   (2 pt flush `Danger` ring) in its own finish (`Neutral`, `Positive`,
//!   `Negative`) and clears at `refused_at + flash` (`1` Paint on, `1` Paint
//!   off, `0` B/M/P, `0` `over_reserve`, `0` `chunk_moves`, height invariant).

#![cfg(feature = "default-theme")]

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use kui::core::anim::MotionMode;
use kui::core::cells::Local;
use kui::core::layout::Flex;
use kui::core::node::{NodeId, NodeKind};
use kui::core::phase::{
    BUILD, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui::core::time::FrameInstant;
use kui::core::visits::Visits;
use kui::records::{DeltaCapacity, FrameDelta, GlyphRec, QuadRec};
use kui::text::{DeclaredStyles, FontLibrary, FontLibraryBuilder, StyleId, SystemFonts, TextStyle};
use kui::widgets::chip::{Chip, ChipValue, Led, chip_word_ink};
use kui::widgets::exec::refuse;
use kui::widgets::readout::{Readout, ReadoutRow};
use kui::widgets::{Component, Finish, InlineText, Part, State, Token, Tone, Ui};

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 128,
};

const MS: Duration = Duration::from_millis(1);
const FLASH: Duration = Duration::from_millis(240);
const KIND_LED: u16 = 20;
const KIND_CHIP: u16 = 21;
const KIND_READOUT: u16 = 22;

const WORDS: &[&str] = &["LIVE", "STALE", "RECONNECTING", "DOWN"];

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
        Arc::new(
            FontLibraryBuilder::default()
                .system_fonts(SystemFonts::Curated)
                .build(),
        )
    }))
}

fn step_frame(phases: &mut Phases, full: bool, at: Instant, delta: &mut FrameDelta) -> Visits {
    delta.reset();
    let before = phases.visits();
    let _ = phases.frame_sampled(full, at, delta);
    phases.visits().since(before)
}

fn find_nodes(phases: &Phases, kind_raw: u16) -> Vec<NodeId> {
    let target = NodeKind::new(kind_raw);
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(id) = stack.pop() {
        if let Some(node) = nodes.node(id)
            && node.kind() == target
        {
            out.push(id);
        }
        let kids: Vec<NodeId> = nodes.children(id).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

fn quads_for(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == node.index())
        .flat_map(|s| delta.runs_of(s).iter())
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .copied()
        .collect()
}

fn glyphs_for(delta: &FrameDelta, node: NodeId) -> Vec<GlyphRec> {
    delta
        .segments()
        .iter()
        .filter(|s| s.id.index() == node.index())
        .flat_map(|s| delta.runs_of(s).iter())
        .filter_map(|r| delta.run_records::<GlyphRec>(r))
        .flatten()
        .copied()
        .collect()
}

fn inline24(s: &str) -> InlineText<24> {
    let mut t = InlineText::<24>::new();
    t.try_push_str(s).expect("fits InlineText<24>");
    t
}

kui::core::state! {
    struct RubberStatusState {
        chip: Local<ChipValue>,
        led: Local<Tone>,
        finish: Local<Finish>,
        cost: Local<InlineText<24>>,
        refused: Local<Option<FrameInstant>>,
    }
}

#[derive(PartialEq)]
struct RubberStatusView {
    st: StateId<RubberStatusState>,
    head_style: StyleId,
    body_style: StyleId,
    chip_style: StyleId,
}

impl Component for RubberStatusView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column().gap(8.0), |ui| {
            ui.row(Flex::row().gap(6.0), |ui| {
                ui.add(
                    Chip::of(RubberStatusState::chip(self.st), WORDS, self.chip_style).led(true),
                );
                ui.add(Led::of(RubberStatusState::led(self.st)));
            });
            ui.add(
                Readout::new(2, self.body_style)
                    .head("CONFIRM ORDER", self.head_style)
                    .finish_of(RubberStatusState::finish(self.st))
                    .refused(RubberStatusState::refused(self.st), FLASH)
                    .row(ReadoutRow::pair(
                        "Est. Cost",
                        RubberStatusState::cost(self.st),
                    )),
            );
        });
    }
}

#[test]
fn rubber_chip_and_led_all_tones_and_steady_idle() {
    let mut styles = DeclaredStyles::new();
    let head_style = styles.declare(&TextStyle::default().font_size(14.0));
    let body_style = styles.declare(&TextStyle::default().font_size(12.0));
    let chip_style = styles.declare(&TextStyle::default().font_size(11.0));
    let cfg = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(360, 260, 1.0);
    let themes = kui::theme_rubber::THEME.install(&mut unrooted.lease());
    let look = themes.look();
    let st = unrooted.lease().insert_state(|cx| RubberStatusState {
        chip: cx.local(ChipValue::new(0, Tone::Plain)),
        led: cx.local(Tone::Plain),
        finish: cx.local(Finish::Neutral),
        cost: cx.local(inline24("$4,520.00")),
        refused: cx.local(None),
    });
    let mut phases = unrooted.root(themes.root(RubberStatusView {
        st,
        head_style,
        body_style,
        chip_style,
    }));
    phases.set_motion_mode(MotionMode::Off);

    let t0 = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, t0, &mut delta);
    let chip = find_nodes(&phases, KIND_CHIP)[0];
    let led = find_nodes(&phases, KIND_LED)[0];
    let stats_before = phases.paint_stats();

    let expected_inks = [
        (Tone::Plain, Token::Text),
        (Tone::Muted, Token::Muted),
        (Tone::Positive, Token::PositiveInk),
        (Tone::Negative, Token::NegativeInk),
        (Tone::Warning, Token::WarningInk),
        (Tone::Accent, Token::AccentInk),
    ];

    for (idx, (tone, expected_tok)) in expected_inks.into_iter().enumerate() {
        phases.lease().update(st, |s, m| {
            s.chip.set(m, ChipValue::new(2, tone));
            s.led.set(m, tone);
        });
        let v = step_frame(&mut phases, false, t0 + MS * (idx as u32 + 1), &mut delta);
        assert_eq!(v.lane(BUILD), 0);
        assert_eq!(v.lane(MEASURE), 0);
        assert_eq!(v.lane(PLACE), 0);
        assert_eq!(v.lane(PROPS), 0);

        let _ = step_frame(&mut phases, true, t0 + MS * (idx as u32 + 1), &mut delta);
        let c_quads = quads_for(&delta, chip);
        let l_quads = quads_for(&delta, led);
        let c_glyphs = glyphs_for(&delta, chip);
        assert_eq!(
            c_quads.len(),
            6,
            "RUBBER Chip (4) + Led (2) = 6 quads for {tone:?}"
        );
        // Verify inline RUBBER LED pip quad (`c_quads[5]`) has valid `[x0, y0, x1, y1]`
        // dimensions: `HINT_LAYOUT.insets.left = 4.0`, `LED_LAYOUT.min = 8x8`.
        let chip_rect = phases.rect(chip).expect("laid out");
        let chip_h = chip_rect[3];
        let expected_ly = 2.0 + 0.5 * (chip_h - 4.0 - 8.0).max(0.0);
        let led_pip = c_quads[5].rect;
        assert!(
            led_pip[0] < led_pip[2] && led_pip[1] < led_pip[3],
            "RUBBER inline LED rect {led_pip:?} must not be inverted for {tone:?}"
        );
        assert!(
            (led_pip[0] - 4.0).abs() < 1e-3
                && (led_pip[1] - expected_ly).abs() < 1e-3
                && ((led_pip[2] - led_pip[0]) - 8.0).abs() < 1e-3
                && ((led_pip[3] - led_pip[1]) - 8.0).abs() < 1e-3,
            "RUBBER inline LED rect {led_pip:?} must equal [4.0, {expected_ly}, 12.0, {}]",
            expected_ly + 8.0
        );
        assert_eq!(l_quads.len(), 2, "RUBBER Led = 2 quads for {tone:?}");
        assert!(!c_glyphs.is_empty());

        let rubber_recipe = kui::theme_rubber::RUBBER.recipe(Part::Chip, tone.finish());
        assert_eq!(
            chip_word_ink(tone, rubber_recipe.look(State::Idle).ink),
            expected_tok
        );
        let expected_paint = look.paint(expected_tok).word();
        for g in &c_glyphs {
            assert_eq!(
                g.color(),
                expected_paint,
                "RUBBER chip {tone:?} must draw in {expected_tok:?}"
            );
        }
    }

    let stats_after = phases.paint_stats();
    assert_eq!(stats_after.over_reserve - stats_before.over_reserve, 0);
    assert_eq!(stats_after.chunk_moves - stats_before.chunk_moves, 0);
    assert!(
        phases.next_paint_wake().is_none(),
        "RUBBER steady LED must schedule 0 wakes"
    );
    assert!(
        phases.next_anim_deadline(t0 + MS * 10).is_none(),
        "RUBBER steady LED must schedule 0 ambient deadlines"
    );
}

#[test]
fn rubber_readout_refusal_under_motion_off_all_finishes() {
    let mut styles = DeclaredStyles::new();
    let head_style = styles.declare(&TextStyle::default().font_size(14.0));
    let body_style = styles.declare(&TextStyle::default().font_size(12.0));
    let chip_style = styles.declare(&TextStyle::default().font_size(11.0));
    let cfg = Config {
        text: Some(TextConfig::new(library(), styles)),
        ..Config::default()
    };

    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(360, 260, 1.0);
    let themes = kui::theme_rubber::THEME.install(&mut unrooted.lease());
    let st = unrooted.lease().insert_state(|cx| RubberStatusState {
        chip: cx.local(ChipValue::new(0, Tone::Positive)),
        led: cx.local(Tone::Positive),
        finish: cx.local(Finish::Neutral),
        cost: cx.local(inline24("$4,520.00")),
        refused: cx.local(None),
    });
    let mut phases = unrooted.root(themes.root(RubberStatusView {
        st,
        head_style,
        body_style,
        chip_style,
    }));
    phases.set_motion_mode(MotionMode::Off);

    let mut now = Instant::now();
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, true, now, &mut delta);
    let readout = find_nodes(&phases, KIND_READOUT)[0];
    let init_rect = phases.rect(readout).expect("laid out");
    let stats_before = phases.paint_stats();

    for (finish, idle_layers, refused_layers) in [
        (Finish::Neutral, 3_usize, 4_usize),
        (Finish::Positive, 4, 5),
        (Finish::Negative, 4, 5),
    ] {
        now += MS * 10;
        phases.lease().update(st, |s, m| {
            s.finish.set(m, finish);
            s.refused.set(m, None);
        });
        let _ = step_frame(&mut phases, true, now, &mut delta);
        let idle_quads = quads_for(&delta, readout);
        assert_eq!(
            idle_quads.len(),
            idle_layers,
            "RUBBER Readout {finish:?} Idle layer count"
        );

        now += MS * 10;
        let fi = FrameInstant::from_input(now);
        phases.lease().update(st, |s, m| {
            refuse(&mut s.refused, m, fi);
        });
        let v_on = step_frame(&mut phases, false, now, &mut delta);
        assert_eq!(v_on.lane(BUILD), 0, "RUBBER {finish:?}: refusal on 0 Build");
        assert_eq!(
            v_on.lane(MEASURE),
            0,
            "RUBBER {finish:?}: refusal on 0 Measure"
        );
        assert_eq!(v_on.lane(PLACE), 0, "RUBBER {finish:?}: refusal on 0 Place");
        assert_eq!(v_on.lane(PROPS), 0, "RUBBER {finish:?}: refusal on 0 Props");
        assert_eq!(v_on.lane(PAINT), 1, "RUBBER {finish:?}: refusal on 1 Paint");
        assert_eq!(phases.rect(readout).expect("laid out"), init_rect);

        let ref_quads = quads_for(&delta, readout);
        assert_eq!(
            ref_quads.len(),
            refused_layers,
            "RUBBER Readout {finish:?} Refused adds flush Danger ring under MotionMode::Off"
        );
        assert_ne!(ref_quads, idle_quads);
        assert_eq!(phases.next_paint_wake(), Some(now + FLASH));

        let v_off = step_frame(&mut phases, false, now + FLASH, &mut delta);
        assert_eq!(v_off.lane(BUILD), 0);
        assert_eq!(v_off.lane(MEASURE), 0);
        assert_eq!(v_off.lane(PLACE), 0);
        assert_eq!(v_off.lane(PROPS), 0);
        assert_eq!(v_off.lane(PAINT), 1);
        assert_eq!(quads_for(&delta, readout), idle_quads);
        assert!(phases.next_paint_wake().is_none());
        now += FLASH;
    }

    let stats_after = phases.paint_stats();
    assert_eq!(stats_after.over_reserve - stats_before.over_reserve, 0);
    assert_eq!(stats_after.chunk_moves - stats_before.chunk_moves, 0);
}
