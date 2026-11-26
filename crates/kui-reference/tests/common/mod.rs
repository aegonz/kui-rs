//! Shared test helpers for `kui-reference` integration suites (`headless` and
//! `allocations`): widget geometry walker, snapshot seeding for fresh-window
//! incremental equivalence checks, and harness spawning.

#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use kui::core::node::{NodeFlags, NodeId, NodeKind};
use kui::prelude::*;
use kui::testing::{Env, Harness, Tapped, shared_font_library, tap};
use kui_reference::{
    AppHandles, AppState, AppStyles, DECK, FIELD_CAPACITY, Reference, format_count,
    options_with_fonts, root, setup,
};

/// Plain snapshot of `RA0`'s model and scroll state, used to seed a fresh
/// window for incremental-equals-fresh comparisons.
#[derive(Debug, Clone, PartialEq)]
pub struct AppSnapshot {
    pub count: u32,
    pub symbol: FieldValue,
    pub note: FieldValue,
    pub submissions: u32,
    pub last_submitted: InlineText<96>,
    pub scroll_offset: [f32; 2],
}

/// Read the complete model and scroll snapshot from `window`.
pub fn snapshot(window: &mut CoreWindow, handles: AppHandles) -> AppSnapshot {
    let lease = window.lease();
    let app = lease.state(handles.app).expect("AppState installed");
    AppSnapshot {
        count: *app.count.get(&lease),
        symbol: app.symbol.get(&lease).clone(),
        note: app.note.get(&lease).clone(),
        submissions: *app.submissions.get(&lease),
        last_submitted: *app.last_submitted.get(&lease),
        scroll_offset: ScrollState::get_offset(&lease, handles.scroll),
    }
}

/// Install the M1 theme and populate `window` from `snap`, for building a fresh
/// window matching an incremental window's exact model state.
pub fn setup_snapshot(window: &mut CoreWindow, snap: &AppSnapshot) -> AppHandles {
    let mut lease = window.lease();
    let themes =
        Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER).install(&mut lease);
    assert!(Root::<Reference>::set_look(&mut lease, themes.look()));
    let app = lease.insert_state(|cx| AppState {
        count: cx.local(snap.count),
        count_text: cx.local(format_count(snap.count)),
        symbol: FieldState::with_capacity(cx, FIELD_CAPACITY),
        note: FieldState::with_capacity(cx, FIELD_CAPACITY),
        submissions: cx.local(snap.submissions),
        last_submitted: cx.local(snap.last_submitted),
    });
    let _ = lease.update(app, |st, marks| {
        st.symbol.edit(marks, |v| *v = snap.symbol.clone());
        st.note.edit(marks, |v| *v = snap.note.clone());
    });
    let scroll =
        lease.insert_state(|cx| ScrollState::at(cx, snap.scroll_offset[0], snap.scroll_offset[1]));
    let handles = AppHandles { app, scroll };
    let root_id = lease.root();
    lease
        .body_mut::<Root<Reference>>(root_id)
        .expect("window root is Root<Reference>")
        .component
        .handles = Some(handles);
    handles
}

#[derive(Debug, Clone, Copy)]
pub struct RectPts {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl RectPts {
    pub fn center(self) -> (f32, f32) {
        (
            f32::midpoint(self.x0, self.x1),
            f32::midpoint(self.y0, self.y1),
        )
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ScreenWidgets {
    pub inc_btn: (NodeId, RectPts),
    pub symbol_field: (NodeId, RectPts),
    pub note_field: (NodeId, RectPts),
    pub submit_btn: (NodeId, RectPts),
    pub scroll_vp: (NodeId, RectPts),
}

/// Walk the live node tree in tree order and compute each node's window-space
/// rect `[x0, y0, x1, y1]` in logical points.
pub fn collect_window_rects(harness: &Harness) -> Vec<(NodeId, NodeKind, NodeFlags, RectPts)> {
    let phases = harness.core().phases();
    let nodes = phases.nodes();
    let mut out = Vec::new();
    fn visit(
        phases: &kui::core::phase::Phases,
        id: NodeId,
        parent_origin: [f32; 2],
        out: &mut Vec<(NodeId, NodeKind, NodeFlags, RectPts)>,
    ) {
        let Some(node) = phases.nodes().node(id) else {
            return;
        };
        let [rx, ry, rw, rh] = phases.rect(id).unwrap_or([0.0; 4]);
        let x0 = parent_origin[0] + rx;
        let y0 = parent_origin[1] + ry;
        out.push((
            id,
            node.kind(),
            node.flags(),
            RectPts {
                x0,
                y0,
                x1: x0 + rw,
                y1: y0 + rh,
            },
        ));
        let [ox, oy] = phases.child_offset(id);
        let child_origin = [x0 + ox, y0 + oy];
        if let Some(children) = phases.nodes().children(id) {
            for c in children {
                visit(phases, c, child_origin, out);
            }
        }
    }
    visit(phases, harness.root(), [0.0, 0.0], &mut out);
    assert!(!nodes.is_empty());
    out
}

pub fn locate_widgets(harness: &Harness) -> ScreenWidgets {
    let all = collect_window_rects(harness);
    let focusables: Vec<(NodeId, RectPts)> = all
        .iter()
        .filter(|(_, _, flags, _)| flags.contains(NodeFlags::FOCUSABLE))
        .map(|&(id, _, _, rect)| (id, rect))
        .collect();
    assert_eq!(
        focusables.len(),
        4,
        "RA0 has exactly 4 focusable controls (Increment, Symbol, Note, Submit)"
    );
    let scroll_vp = all
        .iter()
        .find(|(_, _, flags, _)| flags.contains(NodeFlags::SCROLLS_Y))
        .map(|&(id, _, _, rect)| (id, rect))
        .expect("RA0 has a vertical Scroll viewport");
    ScreenWidgets {
        inc_btn: focusables[0],
        symbol_field: focusables[1],
        note_field: focusables[2],
        submit_btn: focusables[3],
        scroll_vp,
    }
}

pub fn spawn_app(
    env: Env,
    snap: Option<&AppSnapshot>,
) -> (Harness, AppHandles, AppStyles, Arc<Mutex<Tapped>>) {
    let fonts = shared_font_library();
    let (opts, styles) = options_with_fonts(Arc::clone(&fonts));
    let tapped = Arc::new(Mutex::new(Tapped::default()));
    let mut handles: Option<AppHandles> = None;
    let harness = Harness::tapped_with_setup(
        env.with_background(DECK),
        opts.config,
        root(styles),
        |window| {
            handles = Some(match snap {
                Some(s) => setup_snapshot(window, s),
                None => setup(window),
            });
        },
        tap(&tapped),
    );
    (harness, handles.expect("setup ran"), styles, tapped)
}
