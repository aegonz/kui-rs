//! [`kui::App::catalog`]: a window draws a part of a catalog the app
//! registered with its theme's row for it; two catalogs with one id stop
//! the window's setup; a part of a catalog not registered stops a debug
//! build when drawn.

// The facade takes no dev-dependency (kui-core's `tests/dependency_gate.rs`):
// these run with `--features testing`, and in a workspace test run, where
// kui-reference's dev-dependency turns `testing` on.
#![cfg(all(feature = "testing", feature = "default-theme"))]

use std::sync::Mutex;

use kui::body::{Body, CatalogId, MountSpec, NodeKind, PaintCx, Rd, Widget, WidgetProps, lane};
use kui::catalog::{Catalog, PartId, PartSpec, room};
use kui::core::node::SegmentSpec;
use kui::prelude::*;
use kui::testing::{Env, Harness, fonts_for};
use kui::widgets::feel::Recipe;
use kui::widgets::panels;
use kui::widgets::{Finish, Part};

/// The recipes the reader was given, by address.
static SEEN: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// A node that reads the action pad's recipe in every finish in Paint, and
/// draws nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Reader;

struct ReaderBody;

impl Body for ReaderBody {
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        let w = rd.widget::<Reader>();
        let read: Vec<usize> = Finish::ALL
            .iter()
            .map(|&finish| {
                let recipe: *const Recipe = w.look.recipe(rd, panels::ACTION_PAD, finish);
                recipe as usize
            })
            .collect();
        SEEN.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(read);
    }
}

impl Widget for Reader {
    type Body = ReaderBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::of(CatalogId::TEST, 237)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> ReaderBody {
        ReaderBody
    }
}

#[derive(PartialEq)]
struct Screen;

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(Reader);
    }
}

/// `app`'s window on [`Screen`], past its first frames.
fn open(app: &App) -> Harness {
    let mut harness =
        Harness::with_options(Env::PANEL, app.options(), |cx| app.setup(cx, |_| Screen));
    harness.steps(1);
    harness
}

/// A catalog under the panels catalog's id that is not it.
static TWIN_SPECS: [PartSpec; 1] = [PartSpec::new(1, &room::NONE)
    .falls_back_to(Part::BASE.id())
    .named("TWIN", PartId::of(CatalogId::PANELS, 0))];
static TWIN: Catalog = Catalog::new(CatalogId::PANELS, "twin", &[], &TWIN_SPECS);

/// The app registers the panels catalog: the action pad draws Soft
/// Rubber's row for it.
#[test]
fn a_registered_catalog_draws_the_theme_row() {
    let app = App::new(kui::theme_rubber::THEME);
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts).catalog(&panels::CATALOG);
    let _harness = open(&app);
    let seen = std::mem::take(
        &mut *SEEN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    );
    let want: Vec<usize> = Finish::ALL
        .iter()
        .map(|&finish| {
            let recipe: *const Recipe =
                kui::theme_rubber::RUBBER.recipe(panels::ACTION_PAD, finish);
            recipe as usize
        })
        .collect();
    assert!(!seen.is_empty(), "the reader painted");
    assert_eq!(
        &seen[..want.len()],
        &want[..],
        "Soft Rubber's action pad row"
    );
}

/// Two catalogs with one id stop the window's setup.
#[test]
#[should_panic(expected = "one owner per catalog id")]
fn two_catalogs_with_one_id_stop_the_setup() {
    let app = App::new(kui::theme_rubber::THEME);
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts).catalog(&panels::CATALOG).catalog(&TWIN);
    let _harness = open(&app);
}

/// A part of a catalog the app did not register stops a debug build when
/// drawn.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "its catalog is not registered")]
fn an_unregistered_catalog_stops_a_debug_build() {
    let app = App::new(kui::theme_rubber::THEME);
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let _harness = open(&app);
}
