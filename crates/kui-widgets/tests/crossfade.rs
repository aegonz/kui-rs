//! Integration & zero-allocation proofs for `WT2` scheme and palette 180 ms
//! premultiplied linear cross-fade (`Themes::SCHEME_FADE`, `set_crossfade`,
//! `switch_scheme_over`, `switch_palette_over`, `scheme_action`,
//! `palette_action`).

use std::time::{Duration, Instant};

use kui_core::anim::{Curve, MotionMode};
use kui_core::phase::{BUILD, Config, DemandClass, MEASURE, PAINT, PLACE, PROPS, Phases};
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta, PaletteEntry};
use kui_widgets::probe;
use kui_widgets::theme::{
    ACCENT_TOKENS, APP_SLOTS, AccentBlock, CHROME_TOKENS, ChromeBlock, Scheme, Srgb, Token,
};
use kui_widgets::{Button, Component, Look, Theme, Themes, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Nominal 120 Hz lead-in subtracted on first sampled frame (`8_333_333 ns`).
const LEAD: Duration = Duration::from_nanos(8_333_333);

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 128,
    runs: 256,
    edits: 128,
    ids: 256,
};

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

fn lane_counts(phases: &Phases, before: kui_core::visits::Visits) -> [u64; 5] {
    let v = phases.visits().since(before);
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

fn lerp(a: PaletteEntry, b: PaletteEntry, e: f32) -> PaletteEntry {
    let e = e.clamp(0.0, 1.0);
    PaletteEntry {
        rgba: [
            a.rgba[0] + (b.rgba[0] - a.rgba[0]) * e,
            a.rgba[1] + (b.rgba[1] - a.rgba[1]) * e,
            a.rgba[2] + (b.rgba[2] - a.rgba[2]) * e,
            a.rgba[3] + (b.rgba[3] - a.rgba[3]) * e,
        ],
    }
}

fn assert_slice_close(actual: &[PaletteEntry], expected: &[PaletteEntry], tol: f32, ctx: &str) {
    assert_eq!(actual.len(), expected.len(), "{ctx}: slice length mismatch");
    for (i, (a, b)) in actual.iter().zip(expected).enumerate() {
        for c in 0..4 {
            assert!(
                (a.rgba[c] - b.rgba[c]).abs() <= tol,
                "{ctx}: slot+{i} channel {c} mismatch: actual={:?} expected={:?}",
                a.rgba,
                b.rgba
            );
        }
    }
}

/// Shadow palette updated from `FrameDelta::palette_writes()` so we can assert
/// exact full-window palette state parity against a fresh window.
struct PaletteShadow {
    slots: Vec<PaletteEntry>,
}

impl PaletteShadow {
    fn new() -> Self {
        Self {
            slots: vec![PaletteEntry::default(); 512],
        }
    }

    fn apply(&mut self, delta: &FrameDelta) {
        for write in delta.palette_writes() {
            let start = write.first as usize;
            let entries = delta.palette_entries(write);
            let end = start + entries.len();
            if self.slots.len() < end {
                self.slots.resize(end, PaletteEntry::default());
            }
            self.slots[start..end].copy_from_slice(entries);
        }
    }

    fn range(&self, first: u16, len: usize) -> &[PaletteEntry] {
        let start = usize::from(first);
        &self.slots[start..start + len]
    }
}

fn delta_touches_range(delta: &FrameDelta, first: u16, len: usize) -> bool {
    let req_start = u32::from(first);
    let req_end = req_start + len as u32;
    delta.palette_writes().iter().any(|w| {
        let start = w.first;
        let end = start + w.count;
        start < req_end && end > req_start
    })
}

const fn dark_scheme(name: &'static str, bg: u32, bay: u32) -> Scheme {
    probe::SCHEME
        .derive(name)
        .with(Token::Bg, Srgb::hex(bg))
        .with(Token::Bay, Srgb::hex(bay))
        .with(Token::Text, Srgb::hex(0xEE_EE_EE))
}

const fn light_scheme(name: &'static str, bg: u32, bay: u32) -> Scheme {
    probe::SCHEME
        .derive(name)
        .with_dark(false)
        .with(Token::Bg, Srgb::hex(bg))
        .with(Token::Bay, Srgb::hex(bay))
        .with(Token::Text, Srgb::hex(0x18_18_1A))
}

#[derive(PartialEq)]
struct StripView {
    fixed_look: Look,
    pair_look: Look,
    follow_accent_look: Look,
}

impl Component for StripView {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
            ui.add(Button::new(()));
            ui.add(Button::new(()).primary());
            ui.look(self.fixed_look, |ui| {
                ui.add(Button::new(()));
            });
            ui.look(self.pair_look, |ui| {
                ui.add(Button::new(()));
            });
            ui.look(self.follow_accent_look, |ui| {
                ui.add(Button::new(()).primary());
            });
        });
    }
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(99_u64))));
    assert_eq!(planted, 1);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end 6-block scheme cross-fade scenario with fresh-window parity"
)]
fn default_crossfade_is_zero_and_scheme_fade_is_180ms_with_full_block_coverage() {
    assert_eq!(Themes::SCHEME_FADE, Duration::from_millis(180));

    let dark_a = dark_scheme("DarkA", 0x18_1A_1E, 0x24_27_2D);
    let dark_b = dark_scheme("DarkB", 0x10_14_22, 0x1C_22_34);
    let light_a = light_scheme("LightA", 0xF2_F1_EC, 0xE5_E3_DC);
    let pair_dark = dark_scheme("PairDark", 0x22_14_14, 0x33_1E_1E);
    let pair_light = light_scheme("PairLight", 0xFA_EC_E6, 0xF0_DF_D8);
    let pinned_dark = dark_scheme("PinnedDark", 0x0B_0C_0E, 0x15_17_1A);

    let pal_a = probe::PALETTE;
    let pal_b = probe::PALETTE
        .derive("Teal")
        .with(Token::Accent, Srgb::hex(0x00_99_88))
        .with(Token::AccentLo, Srgb::hex(0x00_66_5B));

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = Theme::new(dark_a, pal_a, &probe::FEEL).install(&mut unrooted.lease());
    assert_eq!(
        themes.crossfade(&unrooted.lease()),
        Duration::ZERO,
        "default crossfade on install must stay Duration::ZERO"
    );

    let (dark_b_id, light_id, pair_dark_id, pair_light_id, pinned_dark_id, pal_b_id) = {
        let mut lease = unrooted.lease();
        let db = themes.add_scheme(&mut lease, dark_b);
        let la = themes.add_scheme(&mut lease, light_a);
        let pd = themes.add_scheme(&mut lease, pair_dark);
        let pl = themes.add_scheme(&mut lease, pair_light);
        let pn = themes.add_scheme(&mut lease, pinned_dark);
        let pb = themes.add_palette(&mut lease, pal_b);
        (db, la, pd, pl, pn, pb)
    };

    let (pinned_chrome, pair_chrome, follow_scheme_accent, pinned_accent) = {
        let mut lease = unrooted.lease();
        let pinned_c = themes.fixed_chrome(&mut lease, pinned_dark_id).unwrap();
        let pair_c = themes
            .fixed_chrome_pair(&mut lease, pair_dark_id, pair_light_id)
            .unwrap();
        // Fixed palette `pal_b` solved under the window's scheme (follows scheme!).
        let follow_a = themes
            .fixed_accent(&mut lease, Some(pal_b_id), None)
            .unwrap();
        // Fixed palette `pal_b` pinned under `pinned_dark_id` (never changes!).
        let pinned_a = themes
            .fixed_accent(&mut lease, Some(pal_b_id), Some(pinned_dark_id))
            .unwrap();
        (pinned_c, pair_c, follow_a, pinned_a)
    };

    let root_view = themes.root(StripView {
        fixed_look: themes
            .look()
            .with_chrome(pinned_chrome)
            .with_accent(pinned_accent),
        pair_look: themes.look().with_chrome(pair_chrome),
        follow_accent_look: themes.look().with_accent(follow_scheme_accent),
    });
    let mut phases = unrooted.root(root_view);
    phases.set_viewport(400, 300, 1.0);

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut shadow = PaletteShadow::new();
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    shadow.apply(&delta);
    delta.reset();
    assert!(!phases.wants_frame());

    // Enable 180 ms cross-fade.
    themes.set_crossfade(&mut phases.lease(), Themes::SCHEME_FADE);
    assert_eq!(themes.crossfade(&phases.lease()), Themes::SCHEME_FADE);

    // 1. Same-polarity DarkA -> DarkB switch: cross-fades ambient chrome/accent
    //    and scheme-following fixed accent, leaving `pair_chrome`, `pinned_chrome`,
    //    and `pinned_accent` untouched.
    assert!(themes.set_scheme(&mut phases.lease(), dark_b_id));
    assert!(phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::Decorative);

    // Simulate a 10-minute idle gap before the first sampled frame: anchoring
    // at `t_start - LEAD` ensures the 180 ms cross-fade still plays AND frame 1
    // already shows real progress!
    let t_start = t0 + Duration::from_mins(10);
    let v_before = phases.visits();
    let first_frame = phases.frame_sampled(false, t_start, &mut delta);
    assert!(first_frame.shown, "frame 1 advances via 1-period lead-in");
    assert_eq!(lane_counts(&phases, v_before), [0, 0, 0, 0, 0]);
    assert!(delta.segments().is_empty());
    shadow.apply(&delta);
    assert_ne!(
        shadow.range(ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        &dark_a.entries(),
        "frame 1 must show real progress, not re-publish identical `from`"
    );
    assert_ne!(
        shadow.range(ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        &dark_b.entries(),
        "10-minute idle gap before frame 1 must NOT snap immediately to `to`"
    );
    assert_eq!(
        shadow.range(pair_chrome.base(), CHROME_TOKENS),
        &pair_dark.entries(),
        "same-polarity switch must leave fixed_chrome_pair unchanged"
    );
    assert_eq!(
        shadow.range(pinned_chrome.base(), CHROME_TOKENS),
        &pinned_dark.entries(),
        "pinned fixed_chrome must stay unchanged"
    );
    assert_eq!(
        shadow.range(pinned_accent.base(), ACCENT_TOKENS),
        &pal_b.entries(&pinned_dark),
        "pinned fixed_accent must stay unchanged"
    );
    delta.reset();

    // Verify exact premultiplied midpoint at +90 ms (elapsed = 90 ms + LEAD).
    let mid_elapsed = Duration::from_millis(90) + LEAD;
    let mid_e =
        Curve::EASE.sample((mid_elapsed.as_secs_f64() / Themes::SCHEME_FADE.as_secs_f64()) as f32);
    let v_before = phases.visits();
    phases.frame_sampled(false, t_start + Duration::from_millis(90), &mut delta);
    assert_eq!(lane_counts(&phases, v_before), [0, 0, 0, 0, 0]);
    assert!(delta.segments().is_empty());
    shadow.apply(&delta);
    let expected_chrome: Vec<_> = dark_a
        .entries()
        .iter()
        .zip(dark_b.entries())
        .map(|(&a, b)| lerp(a, b, mid_e))
        .collect();
    assert_slice_close(
        shadow.range(ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        &expected_chrome,
        1e-6,
        "DarkA->DarkB ambient chrome midpoint",
    );
    let expected_follow_a: Vec<_> = pal_b
        .entries(&dark_a)
        .iter()
        .zip(pal_b.entries(&dark_b))
        .map(|(&a, b)| lerp(a, b, mid_e))
        .collect();
    assert_slice_close(
        shadow.range(follow_scheme_accent.base(), ACCENT_TOKENS),
        &expected_follow_a,
        1e-6,
        "DarkA->DarkB scheme-following fixed accent midpoint",
    );
    delta.reset();

    // Settle DarkA -> DarkB at +180 ms.
    phases.frame_sampled(false, t_start + Themes::SCHEME_FADE, &mut delta);
    shadow.apply(&delta);
    delta.reset();
    assert!(!phases.wants_frame());
    assert_eq!(
        shadow.range(ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        &dark_b.entries()
    );
    assert_eq!(
        shadow.range(AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        &pal_a.entries(&dark_b)
    );
    assert_eq!(
        shadow.range(follow_scheme_accent.base(), ACCENT_TOKENS),
        &pal_b.entries(&dark_b)
    );
    assert_eq!(
        shadow.range(pair_chrome.base(), CHROME_TOKENS),
        &pair_dark.entries()
    );

    // 2. Polarity-flipping DarkB -> LightA switch via `scheme_action`:
    //    ambient chrome + ambient accent + scheme-following accent + mode-following
    //    `pair_chrome` MUST ALL cross-fade smoothly!
    let action = themes.scheme_action(light_id);
    phases.lease().fire(&action, ());
    assert!(phases.wants_frame());

    let t_flip = t_start + Duration::from_secs(2);
    phases.frame_sampled(false, t_flip, &mut delta);
    shadow.apply(&delta);
    delta.reset();

    // Check midpoint at +90 ms across ALL 4 fading blocks + 2 untouched pinned blocks.
    let v_before = phases.visits();
    phases.frame_sampled(false, t_flip + Duration::from_millis(90), &mut delta);
    assert_eq!(lane_counts(&phases, v_before), [0, 0, 0, 0, 0]);
    assert!(delta.segments().is_empty());
    shadow.apply(&delta);
    assert_eq!(
        shadow.range(pinned_chrome.base(), CHROME_TOKENS),
        &pinned_dark.entries(),
        "pinned fixed_chrome must remain unchanged during polarity flip"
    );
    assert_eq!(
        shadow.range(pinned_accent.base(), ACCENT_TOKENS),
        &pal_b.entries(&pinned_dark),
        "pinned fixed_accent must remain unchanged during polarity flip"
    );
    let expected_pair: Vec<_> = pair_dark
        .entries()
        .iter()
        .zip(pair_light.entries())
        .map(|(&a, b)| lerp(a, b, mid_e))
        .collect();
    assert_slice_close(
        shadow.range(pair_chrome.base(), CHROME_TOKENS),
        &expected_pair,
        1e-6,
        "DarkB->LightA mode-following fixed_chrome_pair midpoint",
    );
    delta.reset();

    // Settle at +180 ms and assert exact bit-for-bit parity with a fresh window.
    phases.frame_sampled(false, t_flip + Themes::SCHEME_FADE, &mut delta);
    shadow.apply(&delta);
    delta.reset();
    assert!(!phases.wants_frame());
    assert_eq!(phases.pending_class(), DemandClass::None);
    assert_eq!(
        phases.next_anim_deadline(t_flip + Themes::SCHEME_FADE),
        None
    );

    // Fresh reference window directly installed on `light_a`.
    let mut fresh_unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let fresh_themes =
        Theme::new(light_a, pal_a, &probe::FEEL).install(&mut fresh_unrooted.lease());
    let (f_pinned_c, f_pair_c, f_follow_a, f_pinned_a) = {
        let mut l = fresh_unrooted.lease();
        let pd = fresh_themes.add_scheme(&mut l, pair_dark);
        let pl = fresh_themes.add_scheme(&mut l, pair_light);
        let pn = fresh_themes.add_scheme(&mut l, pinned_dark);
        let pb = fresh_themes.add_palette(&mut l, pal_b);
        (
            fresh_themes.fixed_chrome(&mut l, pn).unwrap(),
            fresh_themes.fixed_chrome_pair(&mut l, pd, pl).unwrap(),
            fresh_themes.fixed_accent(&mut l, Some(pb), None).unwrap(),
            fresh_themes
                .fixed_accent(&mut l, Some(pb), Some(pn))
                .unwrap(),
        )
    };
    let mut fresh = fresh_unrooted.root(
        fresh_themes.root(StripView {
            fixed_look: fresh_themes
                .look()
                .with_chrome(f_pinned_c)
                .with_accent(f_pinned_a),
            pair_look: fresh_themes.look().with_chrome(f_pair_c),
            follow_accent_look: fresh_themes.look().with_accent(f_follow_a),
        }),
    );
    fresh.set_viewport(400, 300, 1.0);
    let mut fresh_delta = FrameDelta::with_capacity(CAP);
    let mut fresh_shadow = PaletteShadow::new();
    fresh.frame_sampled(true, t_flip + Themes::SCHEME_FADE, &mut fresh_delta);
    fresh_shadow.apply(&fresh_delta);

    assert_eq!(
        shadow.range(ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        fresh_shadow.range(ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        "ambient chrome exact parity with fresh window"
    );
    assert_eq!(
        shadow.range(AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        fresh_shadow.range(AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        "ambient accent exact parity with fresh window"
    );
    assert_eq!(
        shadow.range(pair_chrome.base(), CHROME_TOKENS),
        fresh_shadow.range(f_pair_c.base(), CHROME_TOKENS),
        "mode-following fixed_chrome_pair exact parity with fresh window"
    );
    assert_eq!(
        shadow.range(follow_scheme_accent.base(), ACCENT_TOKENS),
        fresh_shadow.range(f_follow_a.base(), ACCENT_TOKENS),
        "scheme-following fixed_accent exact parity with fresh window"
    );
    assert_eq!(
        shadow.range(pinned_chrome.base(), CHROME_TOKENS),
        fresh_shadow.range(f_pinned_c.base(), CHROME_TOKENS),
        "pinned chrome exact parity with fresh window"
    );
    assert_eq!(
        shadow.range(pinned_accent.base(), ACCENT_TOKENS),
        fresh_shadow.range(f_pinned_a.base(), ACCENT_TOKENS),
        "pinned accent exact parity with fresh window"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "sequential retarget, cancel, MotionMode::Off, and unsampled snap checks share setup"
)]
fn explicit_switch_over_c0_retarget_cancellation_motion_off_and_unsampled_snap() {
    let dark_a = dark_scheme("DarkA", 0x12_14_18, 0x20_22_28);
    let light_a = light_scheme("LightA", 0xF0_F0_EC, 0xE2_E2_DC);
    let pal_a = probe::PALETTE;
    let pal_b = probe::PALETTE
        .derive("Amber")
        .with(Token::Accent, Srgb::hex(0xE0_88_00))
        .with(Token::AccentLo, Srgb::hex(0xA0_55_00));
    let pal_c = probe::PALETTE
        .derive("Cobalt")
        .with(Token::Accent, Srgb::hex(0x22_66_EE))
        .with(Token::AccentLo, Srgb::hex(0x11_44_AA));

    let mut phases = Phases::new(Config::default(), || {}, ());
    let themes = Theme::new(dark_a, pal_a, &probe::FEEL).install(&mut phases.lease());
    let (light_id, amber_id, cobalt_id, follow_pal_accent) = {
        let mut lease = phases.lease();
        let l = themes.add_scheme(&mut lease, light_a);
        let pb = themes.add_palette(&mut lease, pal_b);
        let pc = themes.add_palette(&mut lease, pal_c);
        // Fixed accent following window's palette under pinned `dark_a`.
        let fa = themes
            .fixed_accent(&mut lease, None, Some(kui_widgets::SchemeId::INSTALLED))
            .unwrap();
        (l, pb, pc, fa)
    };

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut shadow = PaletteShadow::new();
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    shadow.apply(&delta);
    delta.reset();

    // 1. Explicit `switch_palette_over` works even while default `crossfade == Duration::ZERO`,
    //    and C0-retargets mid-flight cleanly without jumping!
    assert_eq!(themes.crossfade(&phases.lease()), Duration::ZERO);
    let dur = Duration::from_millis(200);
    assert!(themes.switch_palette_over(&mut phases.lease(), amber_id, dur));
    phases.frame_sampled(false, t0, &mut delta);
    shadow.apply(&delta);
    delta.reset();

    // Mid-flight at +100 ms: capture exact on-screen ambient accent & fixed accent.
    let t_mid = t0 + Duration::from_millis(100);
    phases.frame_sampled(false, t_mid, &mut delta);
    assert!(
        !delta_touches_range(&delta, ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        "palette fade must not write chrome slots"
    );
    shadow.apply(&delta);
    let mid_ambient = shadow
        .range(AccentBlock::AMBIENT.base(), ACCENT_TOKENS)
        .to_vec();
    let mid_fixed = shadow
        .range(follow_pal_accent.base(), ACCENT_TOKENS)
        .to_vec();
    delta.reset();

    // Mid-flight retarget to `pal_c`: must C0-continue from `mid_ambient` (NOT jump to `pal_b`!).
    assert!(themes.switch_palette_over(&mut phases.lease(), cobalt_id, dur));
    let t_ret_1 = t_mid + LEAD;
    phases.frame_sampled(false, t_ret_1, &mut delta);
    shadow.apply(&delta);
    let step_e = Curve::EASE.sample((LEAD.as_secs_f64() / dur.as_secs_f64()) as f32);
    let want_ambient: Vec<_> = mid_ambient
        .iter()
        .zip(pal_c.entries(&dark_a))
        .map(|(&a, b)| lerp(a, b, step_e))
        .collect();
    let want_fixed: Vec<_> = mid_fixed
        .iter()
        .zip(pal_c.entries(&dark_a))
        .map(|(&a, b)| lerp(a, b, step_e))
        .collect();
    assert_slice_close(
        shadow.range(AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        &want_ambient,
        1e-6,
        "C0 retarget continuity on ambient accent",
    );
    assert_slice_close(
        shadow.range(follow_pal_accent.base(), ACCENT_TOKENS),
        &want_fixed,
        1e-6,
        "C0 retarget continuity on palette-following fixed accent",
    );
    delta.reset();

    // Instant `set_palette` on ambient accent cancels ambient accent fade while
    // leaving `follow_pal_accent` fade running; subsequent frames never clobber it.
    let override_entries = pal_a.entries(&dark_a);
    phases
        .lease()
        .set_palette(AccentBlock::AMBIENT.base(), &override_entries)
        .unwrap();
    phases.frame_sampled(false, t_ret_1 + Duration::from_millis(50), &mut delta);
    shadow.apply(&delta);
    assert_eq!(
        shadow.range(AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        &override_entries
    );
    delta.reset();
    phases.frame_sampled(false, t_ret_1 + dur, &mut delta);
    assert!(!delta_touches_range(
        &delta,
        AccentBlock::AMBIENT.base(),
        ACCENT_TOKENS
    ));
    shadow.apply(&delta);
    assert_eq!(
        shadow.range(follow_pal_accent.base(), ACCENT_TOKENS),
        &pal_c.entries(&dark_a)
    );
    assert!(!phases.wants_frame());
    delta.reset();

    // 2. Runtime `MotionMode::Off` snaps mid-flight `switch_scheme_over` in 1 frame.
    assert!(themes.switch_scheme_over(&mut phases.lease(), light_id, Themes::SCHEME_FADE));
    let t_s = t_ret_1 + Duration::from_secs(1);
    phases.frame_sampled(false, t_s, &mut delta);
    delta.reset();
    phases.frame_sampled(false, t_s + Duration::from_millis(45), &mut delta);
    assert!(phases.wants_frame());
    delta.reset();
    phases.set_motion_mode(MotionMode::Off);
    phases.frame_sampled(false, t_s + Duration::from_millis(60), &mut delta);
    shadow.apply(&delta);
    assert_eq!(
        shadow.range(ChromeBlock::AMBIENT.base(), CHROME_TOKENS),
        &light_a.entries()
    );
    assert!(!phases.wants_frame());
    delta.reset();

    // 3. Unsampled `Phases::frame()` snaps an active `palette_action` fade in 1 frame.
    phases.set_motion_mode(MotionMode::Full);
    themes.set_crossfade(&mut phases.lease(), Themes::SCHEME_FADE);
    let pal_action = themes.palette_action(kui_widgets::PaletteId::INSTALLED);
    phases.lease().fire(&pal_action, ());
    assert!(phases.wants_frame());
    let frame = phases.frame(false, &mut delta);
    assert!(frame.shown);
    shadow.apply(&delta);
    assert_eq!(
        shadow.range(AccentBlock::AMBIENT.base(), ACCENT_TOKENS),
        &pal_a.entries(&light_a)
    );
    assert!(!phases.wants_frame());
}

#[test]
fn warm_many_block_scheme_and_palette_crossfade_allocates_nothing() {
    let dark_a = dark_scheme("DarkA", 0x16_18_1C, 0x22_25_2B);
    let light_a = light_scheme("LightA", 0xF3_F2_ED, 0xE7_E5_DE);
    let pal_b = probe::PALETTE
        .derive("Mint")
        .with(Token::Accent, Srgb::hex(0x00_AA_77));

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = Theme::new(dark_a, probe::PALETTE, &probe::FEEL).install(&mut unrooted.lease());
    // S6: register 10 following fixed blocks (2 chrome pairs + 8 accent pairs/followers
    // = 12 concurrent fading blocks > old 8-pair pool!) within APP_SLOTS.
    let (light_id, pal_b_id, pair_c, follow_a) = {
        let mut lease = unrooted.lease();
        let l = themes.add_scheme(&mut lease, light_a);
        let pb = themes.add_palette(&mut lease, pal_b);
        let pc = themes
            .fixed_chrome_pair(&mut lease, kui_widgets::SchemeId::INSTALLED, l)
            .unwrap();
        for k in 0..2_u32 {
            let dk = dark_scheme("PairD", 0x18_18_20 + k * 0x04_04_04, 0x20_20_28);
            let lt = light_scheme("PairL", 0xE8_E8_F0 - k * 0x04_04_04, 0xE0_E0_E8);
            let d_id = themes.add_scheme(&mut lease, dk);
            let l_id = themes.add_scheme(&mut lease, lt);
            if k == 0 {
                let _ = themes.fixed_chrome_pair(&mut lease, d_id, l_id).unwrap();
            }
            let _ = themes
                .fixed_accent_pair(&mut lease, None, d_id, l_id)
                .unwrap();
            let _ = themes
                .fixed_accent_pair(&mut lease, Some(pb), d_id, l_id)
                .unwrap();
        }
        let fa = themes.fixed_accent(&mut lease, Some(pb), None).unwrap();
        for k in 0..3_u32 {
            let p = probe::PALETTE
                .derive("Extra")
                .with(Token::Accent, Srgb::hex(0x20_80_CC + k * 0x10_10_00));
            let pid = themes.add_palette(&mut lease, p);
            let _ = themes.fixed_accent(&mut lease, Some(pid), None).unwrap();
        }
        themes.set_crossfade(&mut lease, Themes::SCHEME_FADE);
        (l, pb, pc, fa)
    };
    let mut phases = unrooted.root(themes.root(StripView {
        fixed_look: themes.look(),
        pair_look: themes.look().with_chrome(pair_c),
        follow_accent_look: themes.look().with_accent(follow_a),
    }));
    phases.set_viewport(400, 300, 1.0);

    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    // Warm up one complete scheme cross-fade cycle so `PaletteFades` buffer is primed.
    themes.set_scheme(&mut phases.lease(), light_id);
    assert_eq!(phases.active_animations(), 12);
    for step in 0..=12 {
        phases.frame_sampled(false, t0 + Duration::from_millis(step * 16), &mut delta);
        delta.reset();
    }
    assert!(!phases.wants_frame());

    // Measure full round-trip across all 12 concurrent fading blocks (scheme switch +
    // mid-flight retarget + palette switch + settle): ZERO heap allocations, ZERO visits!
    let t1 = t0 + Duration::from_secs(5);
    let visits_before = phases.visits();
    let mut seg_writes = 0usize;
    let (allocs, ()) = allocations(|| {
        themes.set_scheme(&mut phases.lease(), kui_widgets::SchemeId::INSTALLED);
        assert_eq!(phases.active_animations(), 12);
        for step in 0..6 {
            phases.frame_sampled(false, t1 + Duration::from_millis(step * 16), &mut delta);
            seg_writes += delta.segments().len();
            delta.reset();
        }
        // Mid-flight retarget back to light + palette switch.
        themes.set_scheme(&mut phases.lease(), light_id);
        themes.set_palette(&mut phases.lease(), pal_b_id);
        for step in 6..=20 {
            phases.frame_sampled(false, t1 + Duration::from_millis(step * 16), &mut delta);
            seg_writes += delta.segments().len();
            delta.reset();
        }
    });
    assert_eq!(
        allocs, 0,
        "warm 12-block cross-fade must allocate zero heap blocks"
    );
    assert_eq!(lane_counts(&phases, visits_before), [0, 0, 0, 0, 0]);
    assert_eq!(seg_writes, 0);
    assert!(!phases.wants_frame());
}

/// A fixed block placed across slot 512 fades with the rest of a scheme
/// switch and allocates nothing on the fade's frames, once a first fade
/// (the ambient accent block's alone) has made the fade mirror: the mirror
/// holds every theme slot from the start, so a block placed high never
/// grows it.
#[test]
fn fade_high_block_zero_alloc() {
    let dark_a = dark_scheme("DarkA", 0x16_18_1C, 0x22_25_2B);
    let light_a = light_scheme("LightA", 0xF3_F2_ED, 0xE7_E5_DE);
    let pal_b = probe::PALETTE
        .derive("Mint")
        .with(Token::Accent, Srgb::hex(0x00_AA_77));

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let themes = Theme::new(dark_a, probe::PALETTE, &probe::FEEL).install(&mut unrooted.lease());
    let (light_id, pal_b_id, high) = {
        let mut lease = unrooted.lease();
        let light = themes.add_scheme(&mut lease, light_a);
        let mint = themes.add_palette(&mut lease, pal_b);
        // Four chrome blocks that follow nothing fill slots 115..503.
        for k in 0..4_u32 {
            let bg = 0x20_20_20 + k * 0x04_04_04;
            let scheme = themes.add_scheme(&mut lease, dark_scheme("Fixed", bg, bg));
            let _ = themes.fixed_chrome(&mut lease, scheme).unwrap();
        }
        // Mint's accent under the window's scheme: it follows a scheme
        // switch, not a palette one.
        let high = themes.fixed_accent(&mut lease, Some(mint), None).unwrap();
        themes.set_crossfade(&mut lease, Themes::SCHEME_FADE);
        (light, mint, high)
    };
    let base = usize::from(high.base());
    assert!(
        base < 512 && base + ACCENT_TOKENS > 512,
        "the block crosses slot 512: {base}"
    );
    let mut phases = unrooted.root(themes.root(StripView {
        fixed_look: themes.look(),
        pair_look: themes.look(),
        follow_accent_look: themes.look().with_accent(high),
    }));
    phases.set_viewport(400, 300, 1.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    // The first fade: the window's palette, so the ambient accent block
    // alone.
    assert!(themes.set_palette(&mut phases.lease(), pal_b_id));
    assert_eq!(phases.active_animations(), 1);
    for step in 0..=15 {
        phases.frame_sampled(false, t0 + Duration::from_millis(step * 16), &mut delta);
        delta.reset();
    }
    assert!(!phases.wants_frame());

    let mut shadow = PaletteShadow::new();
    shadow
        .slots
        .resize(usize::from(APP_SLOTS), PaletteEntry::default());
    let t1 = t0 + Duration::from_secs(5);
    let mut touched = false;
    let (allocs, ()) = allocations(|| {
        assert!(themes.set_scheme(&mut phases.lease(), light_id));
        assert_eq!(
            phases.active_animations(),
            3,
            "chrome, accent, the high block"
        );
        for step in 0..=15 {
            phases.frame_sampled(false, t1 + Duration::from_millis(step * 16), &mut delta);
            touched |= delta_touches_range(&delta, high.base(), ACCENT_TOKENS);
            shadow.apply(&delta);
            delta.reset();
        }
    });
    assert_eq!(
        allocs, 0,
        "a scheme fade over a block past slot 512 allocates nothing"
    );
    assert!(touched, "the high block faded");
    assert!(!phases.wants_frame());
    assert_eq!(
        shadow.range(high.base(), ACCENT_TOKENS),
        &pal_b.entries(&light_a),
        "the high block settles on Mint under the new scheme"
    );
}

#[test]
fn fixed_accent_pair_crossfades_on_polarity_flip_and_palette_switch() {
    let dark_a = dark_scheme("DarkA", 0x18_1A_1E, 0x24_27_2D);
    let dark_b = dark_scheme("DarkB", 0x10_14_22, 0x1C_22_34);
    let light_a = light_scheme("LightA", 0xF2_F1_EC, 0xE5_E3_DC);
    let pair_dark = dark_scheme("PairDark", 0x22_14_14, 0x33_1E_1E);
    let pair_light = light_scheme("PairLight", 0xFA_EC_E6, 0xF0_DF_D8);
    let pal_b = probe::PALETTE
        .derive("Teal")
        .with(Token::Accent, Srgb::hex(0x00_99_88))
        .with(Token::AccentLo, Srgb::hex(0x00_66_5B));

    let mut phases = Phases::new(Config::default(), || {}, ());
    let themes = Theme::new(dark_a, probe::PALETTE, &probe::FEEL).install(&mut phases.lease());
    let (dark_b_id, light_id, pal_b_id, pair_accent) = {
        let mut l = phases.lease();
        let db = themes.add_scheme(&mut l, dark_b);
        let la = themes.add_scheme(&mut l, light_a);
        let pd = themes.add_scheme(&mut l, pair_dark);
        let pl = themes.add_scheme(&mut l, pair_light);
        let pb = themes.add_palette(&mut l, pal_b);
        let pa = themes.fixed_accent_pair(&mut l, None, pd, pl).unwrap();
        themes.set_crossfade(&mut l, Themes::SCHEME_FADE);
        (db, la, pb, pa)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut shadow = PaletteShadow::new();
    let t0 = Instant::now();
    phases.frame_sampled(true, t0, &mut delta);
    shadow.apply(&delta);
    delta.reset();

    // Same-polarity DarkA -> DarkB must NOT touch fixed_accent_pair.
    assert!(themes.set_scheme(&mut phases.lease(), dark_b_id));
    phases.frame_sampled(false, t0, &mut delta);
    shadow.apply(&delta);
    delta.reset();
    phases.frame_sampled(false, t0 + Themes::SCHEME_FADE, &mut delta);
    shadow.apply(&delta);
    delta.reset();
    assert_eq!(
        shadow.range(pair_accent.base(), ACCENT_TOKENS),
        &probe::PALETTE.entries(&pair_dark)
    );

    // Polarity-flipping DarkB -> LightA cross-fades fixed_accent_pair smoothly.
    let t1 = t0 + Duration::from_secs(1);
    assert!(themes.set_scheme(&mut phases.lease(), light_id));
    phases.frame_sampled(false, t1, &mut delta);
    shadow.apply(&delta);
    delta.reset();
    let mid_elapsed = Duration::from_millis(90) + LEAD;
    let mid_e =
        Curve::EASE.sample((mid_elapsed.as_secs_f64() / Themes::SCHEME_FADE.as_secs_f64()) as f32);
    phases.frame_sampled(false, t1 + Duration::from_millis(90), &mut delta);
    shadow.apply(&delta);
    delta.reset();
    let expected_mid: Vec<_> = probe::PALETTE
        .entries(&pair_dark)
        .iter()
        .zip(probe::PALETTE.entries(&pair_light))
        .map(|(&a, b)| lerp(a, b, mid_e))
        .collect();
    assert_slice_close(
        shadow.range(pair_accent.base(), ACCENT_TOKENS),
        &expected_mid,
        1e-6,
        "fixed_accent_pair polarity-flip midpoint",
    );
    phases.frame_sampled(false, t1 + Themes::SCHEME_FADE, &mut delta);
    shadow.apply(&delta);
    delta.reset();
    assert_eq!(
        shadow.range(pair_accent.base(), ACCENT_TOKENS),
        &probe::PALETTE.entries(&pair_light)
    );

    // Palette switch cross-fades window-palette fixed_accent_pair solved under pair_light.
    let t2 = t1 + Duration::from_secs(1);
    assert!(themes.set_palette(&mut phases.lease(), pal_b_id));
    phases.frame_sampled(false, t2, &mut delta);
    delta.reset();
    phases.frame_sampled(false, t2 + Themes::SCHEME_FADE, &mut delta);
    shadow.apply(&delta);
    assert_eq!(
        shadow.range(pair_accent.base(), ACCENT_TOKENS),
        &pal_b.entries(&pair_light)
    );
}
