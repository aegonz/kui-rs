//! Shared test helpers for `kui-reference` integration suites (`headless`,
//! `allocations`, `keep` and `keep_read_only`): widget geometry walker,
//! snapshot seeding for fresh-window incremental equivalence checks, harness
//! spawning, and opening the app's store again while its last one closes.

#![allow(dead_code)]

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use kui::app::{CoreWindow, LastLaunch};
use kui::core::node::{NodeFlags, NodeId, NodeKind};
use kui::persist::OpenError;
use kui::prelude::*;
use kui::testing::{Env, Harness, Tapped, fonts_for, tap};
use kui::theme::Themes;
use kui::widgets::AppRoot;
use kui_reference::app;
use kui_reference::basics::{Keep, Reference, format_count};

/// Plain snapshot of `RA0`'s model and scroll state, used to seed a fresh
/// window for incremental-equals-fresh comparisons.
#[derive(Debug, Clone, PartialEq)]
pub struct AppSnapshot {
    pub count: u32,
    pub name: FieldValue,
    pub note: FieldValue,
    pub submissions: u32,
    pub last_submitted: InlineText<96>,
    pub scroll_offset: [f32; 2],
}

/// Read the complete model and scroll snapshot from `window`.
pub fn snapshot(window: &mut CoreWindow, screen: Reference) -> AppSnapshot {
    let lease = window.lease();
    let app = lease.state(screen.app()).expect("AppState installed");
    AppSnapshot {
        count: *app.count.get(&lease),
        name: app.name.get(&lease).clone(),
        note: app.note.get(&lease).clone(),
        submissions: *app.submissions.get(&lease),
        last_submitted: *app.last_submitted.get(&lease),
        scroll_offset: ScrollState::get_offset(&lease, screen.scroll()),
    }
}

/// Seed an already-created [`Reference`] screen from `snap` before frame 1,
/// for building a fresh window matching an incremental window's exact model
/// state.
pub fn seed_snapshot(lease: &mut Lease<'_>, screen: Reference, snap: &AppSnapshot) {
    let _ = lease.update(screen.app(), |st, marks| {
        let _ = st.count.set(marks, snap.count);
        let _ = st.count_text.set(marks, format_count(snap.count));
        st.name.edit(marks, |v| *v = snap.name.clone());
        st.note.edit(marks, |v| *v = snap.note.clone());
        let _ = st.submissions.set(marks, snap.submissions);
        let _ = st.last_submitted.set(marks, snap.last_submitted);
    });
    ScrollState::set_offset(
        lease,
        screen.scroll(),
        snap.scroll_offset[0],
        snap.scroll_offset[1],
    );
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
    pub name_field: (NodeId, RectPts),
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
        "RA0 has exactly 4 focusable controls (Increment, Name, Note, Submit)"
    );
    let scroll_vp = all
        .iter()
        .find(|(_, _, flags, _)| flags.contains(NodeFlags::SCROLLS_Y))
        .map(|&(id, _, _, rect)| (id, rect))
        .expect("RA0 has a vertical Scroll viewport");
    ScreenWidgets {
        inc_btn: focusables[0],
        name_field: focusables[1],
        note_field: focusables[2],
        submit_btn: focusables[3],
        scroll_vp,
    }
}

/// Open [`app`]'s window headless, from its options with the bundled font
/// and its root as `App::run` builds it (the theme installed, the screen on
/// the deck), seeded from `snap` before frame 1 when given.
pub fn spawn_app(
    env: Env,
    snap: Option<&AppSnapshot>,
) -> (Harness, Reference, Themes, Arc<Mutex<Tapped>>) {
    let app = app();
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let tapped = Arc::new(Mutex::new(Tapped::default()));
    let mut themes = None;
    let harness = Harness::tapped_with_options(
        env,
        app.options(),
        |cx| {
            let body = app.setup(cx, |cx| {
                themes = Some(cx.themes());
                Reference::new(cx)
            });
            if let Some(s) = snap {
                seed_snapshot(cx, *body.component(), s);
            }
            body
        },
        tap(&tapped),
    );
    let screen = *harness
        .body::<AppRoot<Reference>>(harness.root())
        .expect("window root is AppRoot<Reference>")
        .component();
    (harness, screen, themes.expect("the setup ran"), tapped)
}

/// The most running time [`open`] tries again for.
const NO_HURRY: Duration = Duration::from_mins(1);

/// [`Keep::try_open_in`] over `dir`, tried again while the folder's store
/// is still closing: the last launch dropped its last handle as it ended,
/// and a pass of the save thread closes it, which a loaded or stopped
/// machine can run later than an open waits (half a second). At most
/// [`NO_HURRY`] of running time: each try counts what passed since the last,
/// but at most a second, so a run the fence stopped counts little of the
/// stop. Any other error fails the test, and so does a store that does not
/// open for a launch that keeps a session.
pub fn open(last: LastLaunch, dir: &Path) -> Keep {
    let (mut ran, mut at) = (Duration::ZERO, Instant::now());
    loop {
        match Keep::try_open_in(last, Some(dir)) {
            Ok(keep) => {
                assert_eq!(
                    keep.is_open(),
                    last != LastLaunch::Off,
                    "the store in {} is open: {}, for a launch found as {last:?}",
                    dir.display(),
                    keep.is_open()
                );
                return keep;
            }
            Err(OpenError::AlreadyOpen) if ran < NO_HURRY => {
                thread::sleep(Duration::from_millis(5));
                let now = Instant::now();
                ran += now.duration_since(at).min(Duration::from_secs(1));
                at = now;
            }
            Err(e) => panic!(
                "the store in {} did not open after {ran:?} of tries: {e:?}",
                dir.display()
            ),
        }
    }
}
