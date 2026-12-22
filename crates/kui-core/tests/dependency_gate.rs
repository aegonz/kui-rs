//! The workspace's dependency lines, read from `cargo metadata` (every
//! feature on, every target platform) over normal edges, by package id, so
//! two versions of one crate are two nodes. Dev- and build-dependencies are
//! not followed: they never reach a consumer's binary. A KUI crate is a
//! workspace member.
//!
//! - **The core and the host** (Fable counsel 2026-11-20, item 1; HC-3's
//!   gate half): `kui-core` reaches no window, GPU or AppKit crate,
//!   `kui-host` reaches no core crate, and neither reaches `kui-app`, the
//!   crate that joins them. Among KUI crates the core reaches only the
//!   plain data, the exact decimal (`kui-locale`), the locks
//!   (`kui-sync`) and the text engine ([`CORE_ALLOWED`]). The host's direct
//!   dependencies are held to an exact list ([`HOST_DIRECT`], host-seam
//!   note §6), so a new OS binding (a Security, notifications or type
//!   identifier crate) is a reviewed change. Only a
//!   dev-dependency turns on `kui-core`'s `mutants` feature, so no build
//!   that ships can carry a planted bug, and only the dev-dependency of a
//!   package with no example, bench or bin turns on its `counters` (the
//!   overflow counter), so no build that ships, runs or measures counts.
//! - **The facade** (F-212): `kui` depends on exactly the KUI crates it
//!   joins and on nothing else ([`FACADE_DIRECT`] under every feature,
//!   [`FACADE_DIRECT_DEFAULT`] by default, with `kui-tokio` only behind its
//!   `tokio` feature, which `tonic` implies (`tonic` adds no direct
//!   dependency: its gRPC crates come through kui-tokio's own `tonic`), and
//!   `kui-time` behind its default `clock`, which also turns on `kui-app`'s
//!   optional `kui-time` edge, and `kui-persist` behind its default
//!   `persist`, which also turns on `kui-app`'s `session`; without
//!   `persist`, its whole tree reaches neither `kui-persist` nor
//!   `kui-session`). `kui-reference`'s one KUI dependency, normal and dev
//!   alike, is `kui`, and no other crate depends on `kui` (M1 exit 1).
//!   Neither the core nor the host reaches either. `kui-icons` is behind the
//!   default `default-theme` alone, beside the theme, and the facade names no
//!   weight of its own: a facade with no theme links no icon set, and one on
//!   the default theme links that theme's weights (F-1070).
//! - **The widgets** (w-design §2): `kui-widgets`' closure reaches no
//!   crate the core must not, and among KUI crates only the core, what the
//!   core may reach and the clock's crate, `kui-time` (the clock widget's
//!   edge, MT-18) ([`WIDGETS_ALLOWED`]). Neither the core nor the
//!   host reaches it; `kui-app` names it only as a dev-dependency (for
//!   end-to-end M1 widget tests and the headless `theme_switch` proof),
//!   never as a normal or build dependency.
//! - **The dashboard** (ADR-058): `kui-dashboard`'s closure reaches the
//!   widgets and the core's closure ([`DASHBOARD_ALLOWED`]), no theme crate
//!   (it names no look) and no GPU or window crate; neither the widgets nor
//!   the core reach it.
//! - **The table** (`kui-table`): its closure reaches the widgets, the
//!   core's closure and the data worker ([`TABLE_ALLOWED`]: a fed table's
//!   order is the worker's) and nothing above the widgets, no
//!   GPU or window crate, and no `kui-time` by a direct edge (the clock
//!   comes only through the widgets); the widgets do not reach it, and
//!   neither do the core or the host. Its timing frames (`ab`) stay behind
//!   its `testing` feature, as the widgets' do.
//! - **The chart** (`kui-chart`): its closure reaches the widgets, the
//!   core's closure and the locale ([`CHART_ALLOWED`]) and nothing above
//!   the widgets, no GPU or window crate; the widgets do not reach it, and
//!   neither do the core or the host.
//! - **The window proofs** (`kui-proofs`, F-397): an unpublishable
//!   workspace crate with normal dependencies only (zero dev-dependencies)
//!   that builds on-screen window proofs (`theme_switch`, the table
//!   gallery) against `kui-app/metrics`, `kui-widgets`, `kui-table` and
//!   `kui-data` without enabling `kui-core/mutants` or any `testing`
//!   feature (the app's, the renderer's, the host's, the table's, the data
//!   layer's or the widgets'), and reaches neither `kui` nor any benchmark
//!   or oracle crate. No other crate depends on it.
//! - **The leaf crates** (ADR-049 decision 1): `kui-types`, `kui-records`
//!   and `kui-text` are shared by the core, the renderer and the host, so
//!   none reaches a GPU, window or objc2 crate ([`gpu_or_window`]), and each
//!   reaches only the KUI crates below it ([`LEAVES`]): `kui-types` none,
//!   `kui-records` and `kui-text` only `kui-types`. `kui-time` (the clock's
//!   zones and formats, MT-8) is std and Jiff: no KUI crate. Neither the
//!   core nor the host reaches it or any crate of Jiff's family
//!   ([`is_clock`]); the widgets may (the clock widget's edge), and so may
//!   every crate above them once the widgets do. No other crate, in the
//!   workspace or not, names a crate of Jiff's but kui-time and Jiff's own
//!   ([`jiff_namers`]). A planted
//!   widgets-to-clock edge proves that row live. `kui-locale` (the exact
//!   decimal, roadmap 1.9) is std only: no dependency at all, KUI's or
//!   another's; the core reaches it, and through the core every crate
//!   above. A planted `kui-locale -> kui-types` edge proves its rows live.
//!   `kui-sync` (the locks a UI thread shares with lower-priority threads,
//!   lane D 2026-12-10) has no dependency either, so any crate may use it,
//!   the frame crate included; the core reaches it. A planted
//!   `kui-sync -> kui-types` edge proves its rows live.
//!   `kui-icons` (the icon set: its fonts and a constant per icon) reaches
//!   `kui-types` alone, and the widgets never reach it: theme crates and
//!   apps name its icons (an app through the facade's `kui::icons`).
//!   Planted `kui-icons -> kui-text` and `kui-widgets -> kui-icons` edges
//!   prove its rows and the widgets' line live. Every member's normal line
//!   on it names a weight but the facade's, which rides on its theme: with
//!   no weight it does not build, and a lint of the member would not say
//!   so (the crate's guard lets `clippy` through).
//!   The ban names crates, so
//!   each leaf's direct dependencies are also held to an exact list
//!   ([`LEAF_DIRECT`]): a new one fails until it is reviewed against this
//!   rule and listed.
//! - **The renderer** reaches no KUI crate but the plain data
//!   ([`RENDERERS`]): `kui-render` only `kui-records` and `kui-types`; the
//!   renderer bench also the crates the timing check steps (the core with
//!   its text engine, the host and its frame crate, the widgets whose theme
//!   switches it measures, the table whose tick it measures, the data
//!   worker whose steps it measures), the counters
//!   and the perf schema, and no other
//!   KUI crate, through any feature, but `kui-app` behind
//!   `first-light-glyphs` alone (the glyph read's raster source), with
//!   `kui-time` when kui-app's `clock` is on: the bench's
//!   default build and its plain `first-light` build do not link it. (The
//!   bench's own test, `tests/headless.rs`, holds its window crates to
//!   kui-host and first light.)
//! - **`kui-oracle`**, the pixel oracle the renderer is judged against,
//!   reaches no KUI crate but `kui-records` and `kui-types` and no GPU or
//!   window crate: it shares nothing with what it judges.
//! - **`kui-counters`**, the counters the timing check and the allocation
//!   tests read, has no normal dependency: whatever measures may depend on
//!   it.
//! - **The dev bundle tool** (`kui-bundle`, roadmap 1.11b): a build tool
//!   that runs cargo and macOS's own tools, never linked into a program. It
//!   depends on exactly [`BUNDLE_DIRECT`], reaches no KUI crate and no GPU,
//!   window or objc2 crate ([`gpu_or_window`]), and no workspace crate
//!   depends on it, as a normal, dev or build dependency.
//! - **The stores** (`kui-persist`, roadmap 1.12): an app's state kept as
//!   versioned JSON files. It depends on exactly [`PERSIST_DIRECT`] and
//!   reaches no KUI crate, no GPU, window or objc2 crate
//!   ([`gpu_or_window`]), no async runtime ([`RUNTIME_CRATES`]) and no
//!   `libc`. Only the session crate, the app and the facade depend on it
//!   ([`PERSIST_DEPENDANTS`]), as any kind of dependency. The app reaches
//!   it only through its `session` feature: its default build reaches no
//!   kui-persist.
//! - **The session** (`kui-session`, roadmap 1.12): window placement and
//!   view state, kept in one kui-persist store. It depends on exactly
//!   [`SESSION_DIRECT`] and reaches no KUI crate but kui-persist and
//!   kui-types (the remembered values' type), no GPU, window or objc2
//!   crate, no async runtime and no `libc`: the app layer reads the
//!   displays and applies what it resolves. Only the app depends
//!   on it ([`SESSION_DEPENDANTS`]), through its `session` feature.
//! - **The async edge** (k-design §6, R8, R10; ADR-049 lane K): `kui-tokio`
//!   is the one crate that reaches tokio. The core, the host, the frame
//!   clock, the app, the widgets, the dashboard, the looks, the leaves and
//!   the renderer reach no `kui-tokio`, `tokio`,
//!   `tokio-util` or `mio` ([`RUNTIME_CRATES`]), and those that reach no
//!   `futures-*` crate today keep it so ([`NO_FUTURES`]). `kui-tokio`
//!   reaches no GPU, window, host, app or widget crate, among KUI crates
//!   only the core's closure ([`TOKIO_ALLOWED`]), and depends on exactly
//!   [`TOKIO_DIRECT`], `tonic` only as an optional dependency that no
//!   default feature turns on (MT-4). Its `readings` feature (F-497 bar 1's capture hook
//!   on the producer's wake) is asked for by nothing but its own readings
//!   test's required-features: no dependency edge, no feature of any
//!   package, and no other target (S2); `kui-proofs` does not enable it.
//! - **The data worker** (`kui-data`): sorts, filters and totals a
//!   row set on its own thread. Among KUI crates it reaches only the core's
//!   closure ([`DATA_ALLOWED`]), no GPU or window crate, no async runtime
//!   ([`NO_RUNTIME`]) and no `futures-*` crate ([`NO_FUTURES`]), and
//!   depends on exactly [`DATA_DIRECT`].
//! - **The held-wake exits** (F-584): `kui-types`' `metrics` (the count of
//!   each held task wake by the way it went out) enables nothing, and only
//!   `kui-host`'s `metrics` asks for it: no dependency edge and no other
//!   feature, so a build without the host's metrics compiles the held path
//!   with no counting, through any feature unification.
//! - **The pacer's reading context** (F-807): `kui-frame`'s `metrics` (what
//!   each reading was read with) enables nothing, and only `kui-host`'s
//!   `metrics` asks for it, for the same reason.
//! - **The audio fakes** (F-1033): `kui-audio`'s `testing` module (its
//!   fake output, device and property source, and the mixer's comparison
//!   hooks) builds only under its `testing` feature or its own tests, and
//!   only its own dev-dependency (its tests and benches) and the facade's
//!   `testing` ask for that feature. The facade's `audio` alone builds no
//!   fake, and its `testing` alone builds no kui-audio.
//!
//! Each line has a control: a walk that found nothing would fail it rather
//! than pass.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use serde_json::Value;

/// Crates the core must never reach: the window, the GPU, AppKit, the host
/// and the crates above the core. The widgets, the dashboard and the looks
/// are held to it too, so it names no crate the widgets may reach: the
/// clock's crates are [`is_clock`]'s.
const CORE_FORBIDDEN: &[&str] = &[
    "kui-host",
    "kui-render",
    "wgpu",
    "wgpu-core",
    "wgpu-hal",
    "winit",
    "objc2",
    "objc2-app-kit",
    "objc2-quartz-core",
    "objc2-metal",
    "kui-app",
    "kui-audio",
    "kui",
    "kui-chart",
    "kui-dashboard",
    "kui-proofs",
    "kui-reference",
    "kui-table",
    "kui-theme-rubber",
    "kui-theme-trough",
    "kui-tokio",
    "kui-widgets",
];

/// The clock's crate and Jiff's family (`jiff`, and every `jiff-*` crate:
/// its core, its bundled zone data, its macros): neither the core nor the
/// host reaches them. The widgets may (the clock widget's edge), and so may
/// every crate above the widgets, so this rule is asserted for the core and
/// the host alone and is not part of [`CORE_FORBIDDEN`], which the widgets'
/// line also asserts. It matches the family by name, as [`gpu_or_window`]
/// does, so a direct edge to one of Jiff's own crates is caught too.
fn is_clock(name: &str) -> bool {
    name == "kui-time" || is_jiff(name)
}

/// A crate of Jiff's family: `jiff` or a `jiff-*` crate.
fn is_jiff(name: &str) -> bool {
    name == "jiff" || name.starts_with("jiff-")
}

/// The KUI crates `kui-core`'s closure may reach: the plain data, the
/// exact decimal (`kui-locale`, re-exported from `numeric`), the locks
/// (`kui-sync`, the row table's) and the text engine, each window's
/// (`Config::text`), each a leaf. A new one is a review of the core line.
const CORE_ALLOWED: &[&str] = &[
    "kui-locale",
    "kui-records",
    "kui-sync",
    "kui-text",
    "kui-types",
];

/// Crates the host must never reach: the core and the crates above it (and
/// [`is_clock`]'s, asserted beside this list).
const HOST_FORBIDDEN: &[&str] = &[
    "kui-core",
    "kui-app",
    "kui-audio",
    "kui",
    "kui-chart",
    "kui-dashboard",
    "kui-proofs",
    "kui-reference",
    "kui-table",
    "kui-theme-rubber",
    "kui-theme-trough",
    "kui-tokio",
    "kui-widgets",
];

/// `kui-host`'s direct normal dependencies, every target platform: exactly
/// these (host-seam note §6, B1a). The macOS rows are the objc2 bindings it
/// calls AppKit, Foundation, Core Graphics, Metal and Quartz Core through,
/// and `block2` for their completion blocks. A change here is a review of
/// the host's OS surface: a new binding package (a Security, notifications
/// or type-identifier crate) needs its own row, and the host-seam note
/// prefers `#[link]` with raw declarations instead (decision 9). `libc` is
/// here for the list of mounted disks (`file_url.rs`): its record is 2 KiB of
/// fields, and the call has another name on Intel, so a declaration by hand
/// would be the greater risk. Cargo.lock had it already.
const HOST_DIRECT: &[&str] = &[
    "arboard",
    "block2",
    "kui-frame",
    "kui-locale",
    "kui-types",
    "libc",
    "objc2",
    "objc2-app-kit",
    "objc2-core-foundation",
    "objc2-core-graphics",
    "objc2-foundation",
    "objc2-metal",
    "objc2-quartz-core",
    "parking_lot",
    "serde",
    "tracing",
    "uuid",
    "wgpu",
    "winit",
];

/// The async runtime and KUI's edge onto it: only `kui-tokio`, and the
/// facade through its optional `tokio` feature, reach these.
const RUNTIME_CRATES: &[&str] = &["kui-tokio", "tokio", "tokio-util", "mio"];

/// The crates that reach no tokio, `kui-tokio` or `mio`, through any
/// feature: the core, the host, the frame clock, the app, the widgets, the
/// dashboard, the looks, the leaves (the clock's crate among them) and the
/// renderer. The app owns its runtime; KUI's frame path never sees one.
const NO_RUNTIME: &[&str] = &[
    "kui-core",
    "kui-data",
    "kui-host",
    "kui-app",
    "kui-audio",
    "kui-widgets",
    "kui-dashboard",
    "kui-table",
    "kui-chart",
    "kui-text",
    "kui-time",
    "kui-types",
    "kui-locale",
    "kui-sync",
    "kui-icons",
    "kui-records",
    "kui-render",
    "kui-frame",
    "kui-theme-rubber",
    "kui-theme-trough",
];

/// The crates of [`NO_RUNTIME`] that also reach no `futures-*` crate. The
/// host, the app and the renderer reach `futures-util` only through
/// `js-sys` (`uuid`'s and wgpu's wasm targets), which this every-platform
/// graph follows, so they are held to the runtime ban alone.
const NO_FUTURES: &[&str] = &[
    "kui-core",
    "kui-data",
    "kui-widgets",
    "kui-dashboard",
    "kui-table",
    "kui-chart",
    "kui-text",
    "kui-time",
    "kui-types",
    "kui-locale",
    "kui-sync",
    "kui-icons",
    "kui-records",
];

/// The KUI crates `kui-tokio`'s closure may reach: the core and the crates
/// the core may reach.
const TOKIO_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-locale",
    "kui-records",
    "kui-sync",
    "kui-text",
    "kui-types",
];

/// `kui-tokio`'s direct normal dependencies: exactly these (libc on macOS,
/// for the workers' QoS; tracing for the panic log; futures-core for the
/// `Stream` a link's transport gives, MT-D1 KA3; tonic, only under the
/// feature of that name, for the gRPC transport, MT-4 K3a). A change here
/// is a review of the async edge's line.
const TOKIO_DIRECT: &[&str] = &[
    "futures-core",
    "kui-core",
    "kui-types",
    "libc",
    "tokio",
    "tokio-util",
    "tonic",
    "tracing",
];

/// The KUI crates `kui-data`'s closure may reach: the core and the crates
/// the core may reach, as [`TOKIO_ALLOWED`].
const DATA_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-locale",
    "kui-records",
    "kui-sync",
    "kui-text",
    "kui-types",
];

/// `kui-data`'s direct normal dependencies: exactly these (the row table
/// and the inbox; the query slot's priority-lending lock; libc on macOS,
/// for the worker thread's QoS). A change here is a review of the data
/// worker's line.
const DATA_DIRECT: &[&str] = &["kui-core", "kui-sync", "libc"];

/// The facade's direct normal dependencies under all features (including the
/// default-on `default-theme` and `clock` features and the optional `audio`,
/// `chart`, `data`, `table` and `tokio`): exactly these, all KUI crates, since it
/// only re-exports them.
const FACADE_DIRECT: &[&str] = &[
    "kui-app",
    "kui-audio",
    "kui-chart",
    "kui-core",
    "kui-dashboard",
    "kui-data",
    "kui-icons",
    "kui-persist",
    "kui-records",
    "kui-table",
    "kui-text",
    "kui-theme-rubber",
    "kui-time",
    "kui-tokio",
    "kui-types",
    "kui-widgets",
];

/// The facade's direct normal dependencies in its default build: every one
/// of [`FACADE_DIRECT`] but `kui-tokio`, `kui-audio`, `kui-table`, `kui-data`
/// and `kui-chart`, which only the features of the same names
/// bring (k-design R8, ruling 5). `kui-time` is here while `clock` is on
/// by default (MT-8), `kui-icons` while `default-theme` is (F-1070), and
/// `kui-persist` while `persist` is (design 1.12 §8: the app's own stores,
/// as `kui::persist`; the facade names nothing of kui-session, which
/// kui-app's `session` brings).
const FACADE_DIRECT_DEFAULT: &[&str] = &[
    "kui-app",
    "kui-core",
    "kui-dashboard",
    "kui-icons",
    "kui-persist",
    "kui-records",
    "kui-text",
    "kui-theme-rubber",
    "kui-time",
    "kui-types",
    "kui-widgets",
];

/// The facade's direct normal dependencies when `default-theme`, `clock`
/// and `persist` are turned off (`--no-default-features`): no theme, so no
/// `kui-icons`, and no `kui-persist`.
const FACADE_DIRECT_NO_DEFAULT: &[&str] = &[
    "kui-app",
    "kui-core",
    "kui-dashboard",
    "kui-records",
    "kui-text",
    "kui-types",
    "kui-widgets",
];

/// The KUI crates `kui-widgets`' closure may reach: the core, the crates
/// the core may reach, and the clock's crate (for the clock widget).
const WIDGETS_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-locale",
    "kui-records",
    "kui-sync",
    "kui-text",
    "kui-time",
    "kui-types",
];

/// The KUI crates `kui-dashboard`'s closure may reach besides what the
/// widgets reach ([`kui_above_widgets`]): the widgets and the core's
/// closure. It names no look, so no theme crate.
const DASHBOARD_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-records",
    "kui-text",
    "kui-types",
    "kui-widgets",
];

/// The KUI crates `kui-table`'s closure may reach besides what the
/// widgets reach ([`kui_above_widgets`]): the widgets, the core's closure
/// and the data worker, whose publications order a fed table (design 1.5
/// §3.6.3; `kui-time` is reached only transitively through `kui-widgets`,
/// never directly named by `kui-table`, MT-D3 §3.1).
const TABLE_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-data",
    "kui-records",
    "kui-text",
    "kui-types",
    "kui-widgets",
];

/// The KUI crates `kui-chart`'s closure may reach besides what the widgets
/// reach ([`kui_above_widgets`]): the widgets and the core's closure.
/// `kui-locale` is named although the widgets reach it too: the chart
/// names it directly (its exact amounts, figures and civil dates reach an
/// app as `kui_chart::locale`), so the line holds if the widgets' edge to
/// it goes.
const CHART_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-locale",
    "kui-records",
    "kui-text",
    "kui-types",
    "kui-widgets",
];

/// The KUI crates `kui-theme-rubber`'s closure may reach besides what the
/// widgets reach ([`kui_above_widgets`]): widgets, the core closure and the
/// icon set its glyph roles name (never GPU, host, app, or facade).
const THEME_RUBBER_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-icons",
    "kui-records",
    "kui-text",
    "kui-types",
    "kui-widgets",
];

/// Each leaf crate and the KUI crates its closure may reach.
const LEAVES: &[(&str, &[&str])] = &[
    ("kui-types", &[]),
    ("kui-records", &["kui-types"]),
    ("kui-text", &["kui-types"]),
    ("kui-time", &[]),
    ("kui-locale", &[]),
    ("kui-sync", &[]),
    ("kui-icons", &["kui-types"]),
];

/// Each leaf crate's direct normal dependencies: exactly these. A change
/// here is a review of the leaf rule above.
const LEAF_DIRECT: &[(&str, &[&str])] = &[
    ("kui-types", &["smallvec"]),
    ("kui-records", &["bytemuck", "kui-types"]),
    (
        "kui-text",
        &[
            "cosmic-text",
            "fontdb",
            "kui-types",
            "libc",
            "parking_lot",
            // Colour bitmap glyphs' PNGs (F-772).
            "png",
            "read-fonts",
            "rustc-hash",
            "swash",
            "tracing",
            "unicode-segmentation",
        ],
    ),
    // Jiff: zone rules, the bundled tzdb and the system zone (MT-8).
    ("kui-time", &["jiff"]),
    // std only.
    ("kui-locale", &[]),
    // No dependency: libSystem's lock on Apple targets, std's elsewhere.
    ("kui-sync", &[]),
    // The plain data: an icon's id and a set's faces.
    ("kui-icons", &["kui-types"]),
];

/// Each renderer crate and the KUI crates its closure may reach.
const RENDERERS: &[(&str, &[&str])] = &[
    ("kui-render", &["kui-records", "kui-types"]),
    (
        "kui-render-bench",
        &[
            "kui-core",
            "kui-counters",
            "kui-frame",
            "kui-host",
            // Through the core: the exact decimal and the locks.
            "kui-locale",
            "kui-sync",
            "kui-perf-schema",
            "kui-records",
            "kui-render",
            "kui-text",
            // Through kui-app, when its `clock` is on (this every-feature
            // graph turns it on): the clock's zone data, prewarmed at start.
            "kui-time",
            // Through kui-app, when its `session` is on (this every-feature
            // graph turns it on): the stores' exit flush, and the window's
            // placement. The bench turns it on nowhere.
            "kui-persist",
            "kui-session",
            "kui-types",
            // The glyph read's raster source (F-351): it needs kui-text and
            // kui-render, which may not reach each other, so it lives above
            // both, in kui-app. Optional, behind the bench's
            // `first-light-glyphs` feature alone, through kui-app's
            // `testing` accessor
            // (`the_renderer_bench_links_kui_app_only_for_the_glyph_read`).
            "kui-app",
            // The `widgets/` workloads' frames and the feel switch's render
            // scene (ADR-055, theme-design.md §5): the bench measures the
            // widgets and Soft Rubber look, which kui-render does not reach.
            "kui-theme-rubber",
            "kui-widgets",
            // Through the Soft Rubber look: the icon set its glyph roles
            // name (an icon's id and a set's faces, plain data).
            "kui-icons",
            // The `table/` workload's frames (`kui_table::ab`): the bench
            // measures the table's tick, which kui-render does not reach.
            "kui-table",
            // The `data/` workloads' frames (`kui_data::ab`): the bench
            // measures the data worker's steps, which kui-render does not
            // reach.
            "kui-data",
            // The `chart/` workloads' frames (`kui_chart::ab`): the bench
            // measures the charts' steps, which kui-render does not reach.
            "kui-chart",
        ],
    ),
];

/// The KUI crates `kui-oracle`'s closure may reach.
const ORACLE_ALLOWED: &[&str] = &["kui-records", "kui-types"];

#[derive(Clone)]
struct Graph {
    names: HashMap<String, String>,
    edges: HashMap<String, Vec<String>>,
    /// The workspace members, the KUI crates: name to package id.
    members: BTreeMap<String, String>,
}

/// The workspace's `cargo metadata`, every feature on, read once per run.
fn metadata() -> &'static Value {
    static METADATA: OnceLock<Value> = OnceLock::new();
    METADATA.get_or_init(|| read_metadata(&["--all-features"]))
}

/// `cargo metadata` with `features` (its feature arguments).
fn read_metadata(features: &[&str]) -> Value {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--offline"])
        .args(features)
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("metadata JSON")
}

/// The resolved graph over normal edges, built once per run.
fn graph() -> &'static Graph {
    static GRAPH: OnceLock<Graph> = OnceLock::new();
    GRAPH.get_or_init(|| build_graph(metadata()))
}

fn build_graph(metadata: &Value) -> Graph {
    let names: HashMap<String, String> = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|p| {
            (
                p["id"].as_str().expect("id").to_owned(),
                p["name"].as_str().expect("name").to_owned(),
            )
        })
        .collect();
    let edges = metadata["resolve"]["nodes"]
        .as_array()
        .expect("resolve graph")
        .iter()
        .map(|node| {
            let deps = node["deps"]
                .as_array()
                .expect("deps")
                .iter()
                .filter(|d| {
                    d["dep_kinds"]
                        .as_array()
                        .expect("dep kinds")
                        .iter()
                        .any(|k| k["kind"].is_null())
                })
                .map(|d| d["pkg"].as_str().expect("pkg").to_owned())
                .collect();
            (node["id"].as_str().expect("node id").to_owned(), deps)
        })
        .collect();
    let mut members = BTreeMap::new();
    for id in metadata["workspace_members"]
        .as_array()
        .expect("workspace members")
    {
        let id = id.as_str().expect("member id");
        let name = names[id].clone();
        assert!(
            members.insert(name.clone(), id.to_owned()).is_none(),
            "two workspace members are named {name}"
        );
    }
    Graph {
        names,
        edges,
        members,
    }
}

/// The package id of the workspace member named `root`.
fn id_of<'a>(graph: &'a Graph, root: &str) -> &'a str {
    graph
        .members
        .get(root)
        .unwrap_or_else(|| panic!("{root} is not a workspace member"))
}

/// The names of `root`'s direct normal dependencies.
fn direct(graph: &Graph, root: &str) -> BTreeSet<String> {
    graph.edges[id_of(graph, root)]
        .iter()
        .map(|id| graph.names[id].clone())
        .collect()
}

/// The names of every package `root` reaches over normal edges, itself excluded.
fn reached(graph: &Graph, root: &str) -> BTreeSet<String> {
    let start = id_of(graph, root).to_owned();
    let mut seen = BTreeSet::new();
    let mut stack = vec![start];
    while let Some(id) = stack.pop() {
        for dep in graph.edges.get(&id).map(Vec::as_slice).unwrap_or_default() {
            if seen.insert(dep.clone()) {
                stack.push(dep.clone());
            }
        }
    }
    seen.into_iter()
        .map(|id| graph.names[&id].clone())
        .collect()
}

/// The crates of `forbidden` that `root` reaches.
fn hits(graph: &Graph, root: &str, forbidden: &[&str]) -> Vec<String> {
    let names = reached(graph, root);
    forbidden
        .iter()
        .copied()
        .filter(|f| names.contains(*f))
        .map(str::to_owned)
        .collect()
}

fn assert_reaches_none(graph: &Graph, root: &str, forbidden: &[&str]) {
    let hits = hits(graph, root, forbidden);
    assert!(hits.is_empty(), "{root} reaches {hits:?}");
}

/// The package id of `name`: the workspace member of that name, or else
/// the one package so named.
fn package_id(graph: &Graph, name: &str) -> String {
    (graph.members.get(name).cloned())
        .or_else(|| {
            let mut ids = graph.names.iter().filter(|(_, n)| *n == name);
            let (id, _) = ids.next()?;
            assert!(ids.next().is_none(), "two packages are named {name}");
            Some(id.clone())
        })
        .unwrap_or_else(|| panic!("no package is named {name}"))
}

/// `graph` with one more normal edge, from the package `from` to the
/// package `to`: a planted dependency the lines are run against.
fn with_edge(graph: &Graph, from: &str, to: &str) -> Graph {
    let mut planted = graph.clone();
    let to = package_id(graph, to);
    (planted.edges.get_mut(&package_id(graph, from)))
        .unwrap_or_else(|| panic!("{from} has no node in the resolve graph"))
        .push(to);
    planted
}

/// `graph` without the normal edges from the package `from` to the package
/// `to`, if it has any: the graph a plant is run against when a real edge
/// would hide what the plant proves.
fn without_edge(graph: &Graph, from: &str, to: &str) -> Graph {
    let mut bare = graph.clone();
    let to = package_id(graph, to);
    (bare.edges.get_mut(&package_id(graph, from)))
        .unwrap_or_else(|| panic!("{from} has no node in the resolve graph"))
        .retain(|id| *id != to);
    bare
}

/// What the core's line finds in `graph`: each crate of [`CORE_FORBIDDEN`]
/// and each of [`is_clock`]'s that `kui-core` reaches.
fn core_offences(graph: &Graph) -> Vec<String> {
    let mut found = hits(graph, "kui-core", CORE_FORBIDDEN);
    found.extend(clock_hits(graph, "kui-core"));
    found
}

/// What the host's line finds in `graph`: each crate of [`HOST_FORBIDDEN`]
/// and each of [`is_clock`]'s that `kui-host` reaches.
fn host_offences(graph: &Graph) -> Vec<String> {
    let mut found = hits(graph, "kui-host", HOST_FORBIDDEN);
    found.extend(clock_hits(graph, "kui-host"));
    found
}

/// The crates of [`is_clock`]'s that `root` reaches, by name, sorted.
fn clock_hits(graph: &Graph, root: &str) -> Vec<String> {
    (reached(graph, root).into_iter())
        .filter(|name| is_clock(name))
        .collect()
}

/// What the widgets' line finds in `graph`: each crate the core may not
/// reach (the clock's aside) and each KUI crate outside
/// [`WIDGETS_ALLOWED`] that `kui-widgets` reaches.
fn widgets_offences(graph: &Graph) -> Vec<String> {
    let mut found = hits(graph, "kui-widgets", CORE_FORBIDDEN);
    found.extend(kui_outside(
        graph,
        &reached(graph, "kui-widgets"),
        WIDGETS_ALLOWED,
    ));
    found
}

/// The KUI crates among `names` (a crate above the widgets reaches them)
/// that `allowed` does not list and the widgets do not reach: such a crate
/// may reach what the widgets reach (the clock's crate, once the widgets
/// have their clock), not more.
fn kui_above_widgets(graph: &Graph, names: &BTreeSet<String>, allowed: &[&str]) -> Vec<String> {
    let widgets = reached(graph, "kui-widgets");
    (kui_outside(graph, names, allowed).into_iter())
        .filter(|name| !widgets.contains(name))
        .collect()
}

/// The crates, in the workspace or not, that name a crate of Jiff's family
/// ([`is_jiff`]) as a direct normal dependency, other than the clock's own
/// ([`is_clock`]: kui-time and Jiff's crates), by name, sorted: every
/// other crate reaches the zone data through kui-time alone.
fn jiff_namers(graph: &Graph) -> Vec<String> {
    let namers: BTreeSet<String> = (graph.edges.iter())
        .filter(|(id, deps)| {
            !is_clock(&graph.names[*id]) && deps.iter().any(|dep| is_jiff(&graph.names[dep]))
        })
        .map(|(id, _)| graph.names[id].clone())
        .collect();
    namers.into_iter().collect()
}

/// What the dashboard's line finds in `graph`: each GPU or window crate,
/// each crate the core may not reach but the widgets and the dashboard,
/// and each KUI crate outside [`DASHBOARD_ALLOWED`] and the widgets' reach
/// that `kui-dashboard` reaches, and the dashboard itself if the widgets
/// reach it.
fn dashboard_offences(graph: &Graph) -> Vec<String> {
    let names = reached(graph, "kui-dashboard");
    let mut found: Vec<String> = names.iter().filter(|n| gpu_or_window(n)).cloned().collect();
    found.extend(
        (CORE_FORBIDDEN.iter().copied())
            .filter(|&c| c != "kui-widgets" && c != "kui-dashboard" && names.contains(c))
            .map(str::to_owned),
    );
    found.extend(kui_above_widgets(graph, &names, DASHBOARD_ALLOWED));
    if reached(graph, "kui-widgets").contains("kui-dashboard") {
        found.push("kui-dashboard (from kui-widgets)".to_owned());
    }
    found
}

/// What the table's line finds in `graph`: each GPU or window crate,
/// each crate the core may not reach but the widgets and the table,
/// each KUI crate outside [`TABLE_ALLOWED`] and the widgets' reach that
/// `kui-table` reaches, a direct `kui-table -> kui-time` edge (MT-D3 §3.1),
/// and the table itself if the widgets reach it.
fn table_offences(graph: &Graph) -> Vec<String> {
    let names = reached(graph, "kui-table");
    let mut found: Vec<String> = names.iter().filter(|n| gpu_or_window(n)).cloned().collect();
    found.extend(
        (CORE_FORBIDDEN.iter().copied())
            .filter(|&c| c != "kui-widgets" && c != "kui-table" && names.contains(c))
            .map(str::to_owned),
    );
    found.extend(kui_above_widgets(graph, &names, TABLE_ALLOWED));
    if direct(graph, "kui-table").contains("kui-time") {
        found.push("kui-time (direct from kui-table)".to_owned());
    }
    if reached(graph, "kui-widgets").contains("kui-table") {
        found.push("kui-table (from kui-widgets)".to_owned());
    }
    found
}

/// What the chart's line finds in `graph`: each GPU or window crate, each
/// crate the core may not reach but the widgets and the chart, each KUI
/// crate outside [`CHART_ALLOWED`] and the widgets' reach that `kui-chart`
/// reaches, and the chart itself if the widgets reach it.
fn chart_offences(graph: &Graph) -> Vec<String> {
    let names = reached(graph, "kui-chart");
    let mut found: Vec<String> = names.iter().filter(|n| gpu_or_window(n)).cloned().collect();
    found.extend(
        (CORE_FORBIDDEN.iter().copied())
            .filter(|&c| c != "kui-widgets" && c != "kui-chart" && names.contains(c))
            .map(str::to_owned),
    );
    found.extend(kui_above_widgets(graph, &names, CHART_ALLOWED));
    if reached(graph, "kui-widgets").contains("kui-chart") {
        found.push("kui-chart (from kui-widgets)".to_owned());
    }
    found
}

/// kui-table's timing frames (`ab`) build only for its own tests and for
/// what asks for its `testing` feature (the benches), as kui-widgets' do.
#[test]
fn the_table_keeps_its_timing_frames_behind_testing() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let lib_src = std::fs::read_to_string(root.join("crates/kui-table/src/lib.rs"))
        .expect("read kui-table's lib.rs");
    assert!(
        verify_testing_gated_mod(&lib_src, "pub mod ab;"),
        "pub mod ab; in kui-table/src/lib.rs must stay gated by #[cfg(any(test, feature = \"testing\"))]"
    );
}

/// kui-audio's fakes (`testing`) build only for its own tests and for what
/// asks for its `testing` feature, as the table's timing frames do.
#[test]
fn the_audio_keeps_its_fakes_behind_testing() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let lib_src = std::fs::read_to_string(root.join("crates/kui-audio/src/lib.rs"))
        .expect("read kui-audio's lib.rs");
    assert!(
        verify_testing_gated_mod(&lib_src, "pub mod testing;"),
        "pub mod testing; in kui-audio/src/lib.rs must stay gated by #[cfg(any(test, feature = \"testing\"))]"
    );
}

/// Only kui-audio's own dev-dependency (its tests and benches) and the
/// facade's `testing` ask for kui-audio's `testing`: no normal or build
/// edge and no other feature. The controls are those two asks.
#[test]
fn only_tests_and_the_facades_testing_ask_for_the_audio_fakes() {
    let asks = feature_asks(metadata(), "kui-audio", "testing");
    let own = ("kui-audio".to_owned(), "dev dependency".to_owned());
    let facade = ("kui".to_owned(), "feature testing".to_owned());
    assert!(asks.contains(&own) && asks.contains(&facade), "{asks:?}");
    let shipped: Vec<_> = asks
        .iter()
        .filter(|ask| **ask != own && **ask != facade)
        .collect();
    assert!(
        shipped.is_empty(),
        "the audio fakes reach a shipped build: {shipped:?}"
    );
}

/// The facade's resolved features over normal and build edges (what an
/// app that names those features ships): `audio` alone builds kui-audio
/// with no fake, `audio` with `testing` builds the fakes (the forward is
/// live), and `testing` alone builds no kui-audio (the `?`). `cargo tree`
/// prints a package's features with `{f}`; `-e features` would not show
/// the ones the root package's own features forward.
#[test]
fn the_facades_audio_builds_no_fake() {
    // kui-audio's feature list on each line `cargo tree` prints for it,
    // as `default,testing`; empty when the build has no kui-audio.
    let audio_features = |features: &str| -> Vec<String> {
        let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
        let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
        let output = Command::new(cargo)
            .args(["tree", "--offline", "--manifest-path"])
            .arg(&manifest)
            .args(["-p", "kui", "--features", features])
            .args(["-e", "normal,build", "-f", "{p} [{f}]", "--prefix", "none"])
            .output()
            .expect("run cargo tree on kui");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter(|line| line.starts_with("kui-audio v"))
            .map(|line| {
                let line = line.trim_end_matches(" (*)");
                let (_, list) = line.rsplit_once(" [").expect("a feature list");
                list.trim_end_matches(']').to_owned()
            })
            .collect()
    };
    let has_fakes = |list: &String| list.split(',').any(|feature| feature == "testing");
    let audio = audio_features("audio");
    assert!(
        !audio.is_empty(),
        "control: the facade's audio builds no kui-audio"
    );
    assert!(
        !audio.iter().any(has_fakes),
        "audio alone builds the fakes: {audio:?}"
    );
    let both = audio_features("audio,testing");
    assert!(
        !both.is_empty() && both.iter().all(has_fakes),
        "testing does not forward: {both:?}"
    );
    let testing = audio_features("testing");
    assert!(
        testing.is_empty(),
        "testing alone builds kui-audio: {testing:?}"
    );
}

#[test]
fn the_table_reaches_the_widgets_and_nothing_above_them() {
    let graph = graph();
    let names = reached(graph, "kui-table");
    assert!(
        names.contains("kui-widgets") && names.contains("kui-core"),
        "control: {names:?}"
    );
    let found = table_offences(graph);
    assert!(found.is_empty(), "kui-table reaches {found:?}");
}

/// The chart reaches the widgets, the core's closure and the locale, and
/// nothing above them: no window, GPU or host crate, no look, no table and
/// no data worker; neither the widgets nor the core reach it. The
/// controls: it reaches the widgets, the core and the locale, and planted
/// edges to the table, the renderer, the data worker (which only
/// [`CHART_ALLOWED`] refuses) and from the widgets fail its line.
#[test]
fn the_chart_reaches_the_widgets_and_nothing_above_them() {
    let graph = graph();
    let names = reached(graph, "kui-chart");
    assert!(
        names.contains("kui-widgets") && names.contains("kui-core") && names.contains("kui-locale"),
        "control: {names:?}"
    );
    let found = chart_offences(graph);
    assert!(found.is_empty(), "kui-chart reaches {found:?}");
    let table = with_edge(graph, "kui-chart", "kui-table");
    assert!(
        chart_offences(&table).contains(&"kui-table".to_owned()),
        "control: a chart-to-table edge fails"
    );
    let render = with_edge(graph, "kui-chart", "kui-render");
    assert!(
        chart_offences(&render).contains(&"kui-render".to_owned()),
        "control: a chart-to-renderer edge fails"
    );
    let worker = with_edge(graph, "kui-chart", "kui-data");
    assert_eq!(
        chart_offences(&worker),
        ["kui-data"],
        "control: CHART_ALLOWED alone refuses a chart-to-data-worker edge"
    );
    let below = with_edge(graph, "kui-widgets", "kui-chart");
    assert!(
        chart_offences(&below).contains(&"kui-chart (from kui-widgets)".to_owned()),
        "control: a widgets-to-chart edge fails"
    );
}

#[test]
fn the_core_reaches_no_window_gpu_or_host_crate() {
    let found = core_offences(graph());
    assert!(found.is_empty(), "kui-core reaches {found:?}");
}

/// The control: the core does reach kui-types, so a walk that found
/// nothing would fail here rather than pass.
#[test]
fn the_core_reaches_only_its_listed_kui_crates() {
    let graph = graph();
    let names = reached(graph, "kui-core");
    assert!(names.contains("kui-types"), "{names:?}");
    let offenders = kui_outside(graph, &names, CORE_ALLOWED);
    assert!(offenders.is_empty(), "kui-core reaches {offenders:?}");
}

/// The widgets reach no window, GPU or host crate (the core's forbidden
/// list, which names `kui-widgets` itself: the walk leaves the root out),
/// and no KUI crate the core may not, but the clock's crate, `kui-time`
/// (the clock widget's edge, MT-18). The control: they do reach the core.
#[test]
fn the_widgets_reach_the_core_and_only_the_clock_beyond_what_it_may() {
    let graph = graph();
    let names = reached(graph, "kui-widgets");
    assert!(names.contains("kui-core"), "{names:?}");
    let found = widgets_offences(graph);
    assert!(found.is_empty(), "kui-widgets reaches {found:?}");
}

/// The dashboard reaches no window, GPU or host crate, no theme crate and
/// no KUI crate outside the widgets and the core's closure; and neither
/// the widgets nor the core reach it. The control: it does reach the
/// widgets and the core.
#[test]
fn the_dashboard_reaches_the_widgets_and_nothing_above_them() {
    let graph = graph();
    let names = reached(graph, "kui-dashboard");
    assert!(
        names.contains("kui-widgets") && names.contains("kui-core"),
        "control: {names:?}"
    );
    let found = dashboard_offences(graph);
    assert!(found.is_empty(), "kui-dashboard reaches {found:?}");
}

#[test]
fn the_host_reaches_no_core_crate() {
    let found = host_offences(graph());
    assert!(found.is_empty(), "kui-host reaches {found:?}");
}

/// The names `kui-host` adds to and drops from [`HOST_DIRECT`] in `graph`.
fn host_direct_changes(graph: &Graph) -> (Vec<String>, Vec<String>) {
    let direct = direct(graph, "kui-host");
    let listed: BTreeSet<String> = HOST_DIRECT.iter().map(|&n| n.to_owned()).collect();
    (
        direct.difference(&listed).cloned().collect(),
        listed.difference(&direct).cloned().collect(),
    )
}

/// kui-host depends on exactly its list (host-seam note §6). The control:
/// a planted edge to a crate already in the graph but not on the list
/// (`serde_json`, a dev-dependency of the host's) is found as added, and
/// a list whose one row the graph lacks is found as dropped.
#[test]
fn kui_host_depends_on_exactly_its_list() {
    let graph = graph();
    let (added, dropped) = host_direct_changes(graph);
    assert!(
        added.is_empty() && dropped.is_empty(),
        "kui-host's normal dependencies changed: added {added:?}, dropped {dropped:?}. \
         Check each added crate against the host's line (no core crate; a new OS binding \
         is reviewed against the host-seam note's decision 9), then update HOST_DIRECT"
    );
    let (added, _) = host_direct_changes(&with_edge(graph, "kui-host", "serde_json"));
    assert_eq!(
        added,
        ["serde_json"],
        "a planted kui-host -> serde_json edge"
    );
    let (_, dropped) = host_direct_changes(&without_edge(graph, "kui-host", "uuid"));
    assert_eq!(dropped, ["uuid"], "a removed kui-host -> uuid edge");
}

/// The clock's row is live: a planted `kui-widgets` to `kui-time` edge (the
/// clock widget's, with Jiff behind it) passes the widgets', the
/// dashboard's and both looks' lines, while the same edge planted on the
/// core or the host fails theirs on exactly the clock's crates, named here
/// (kui-time and Jiff's family as kui-time reaches it), and a plant of one
/// of Jiff's own crates fails them too. Above the widgets the clock's crate
/// is allowed only through them: the same edge planted on the dashboard or
/// a look fails its line on a graph where the widgets do not reach the
/// clock: these arms run on the real graph and on one with a
/// widgets-to-clock edge planted (MT-18's), each with that edge taken out
/// by [`without_edge`] first, so they hold whether or not the real graph
/// has it. A
/// crate other than kui-time and Jiff's own that names one of Jiff's,
/// a workspace member or not, fails [`jiff_namers`]. The controls: the
/// plant's closure holds both crates, the bare graph's widgets reach no
/// clock crate, and a planted widgets-to-host edge still fails the widgets'
/// line.
#[test]
fn a_planted_clock_edge_passes_the_widgets_line_and_fails_the_core_and_host() {
    let graph = graph();
    // Jiff and the family crates kui-time reaches through it. jiff-static is
    // here because Jiff 0.2.46 pins it under a never-true
    // `[target."cfg(any())".dependencies]` table, which this every-platform
    // graph follows; a Jiff bump in Cargo.lock may change the list.
    let clock = ["jiff", "jiff-core", "jiff-static", "jiff-tzdb", "kui-time"];

    let widgets = with_edge(graph, "kui-widgets", "kui-time");
    let names = reached(&widgets, "kui-widgets");
    assert!(
        names.contains("kui-time") && names.contains("jiff"),
        "control: the plant reaches the clock's crates: {names:?}"
    );
    assert_eq!(widgets_offences(&widgets), Vec::<String>::new());
    assert_eq!(dashboard_offences(&widgets), Vec::<String>::new());
    assert_eq!(table_offences(&widgets), Vec::<String>::new());
    for (theme, extra) in THEMES {
        assert_eq!(
            theme_offences(&widgets, theme, extra),
            Vec::<String>::new(),
            "{theme}"
        );
    }

    let core = with_edge(graph, "kui-core", "kui-time");
    assert_eq!(core_offences(&core), clock);
    let host = with_edge(graph, "kui-host", "kui-time");
    assert_eq!(host_offences(&host), clock);
    let core = with_edge(graph, "kui-core", "jiff-tzdb");
    assert_eq!(core_offences(&core), ["jiff-tzdb"]);
    let host = with_edge(graph, "kui-host", "jiff-core");
    assert_eq!(host_offences(&host), ["jiff-core"]);

    for base in [graph, &widgets] {
        let bare = without_edge(base, "kui-widgets", "kui-time");
        let reach = reached(&bare, "kui-widgets");
        assert!(
            !reach.iter().any(|name| is_clock(name)),
            "control: the bare graph's widgets reach no clock crate: {reach:?}"
        );
        let early = with_edge(&bare, "kui-dashboard", "kui-time");
        assert_eq!(dashboard_offences(&early), ["kui-time"]);
        let early_table = with_edge(&bare, "kui-table", "kui-time");
        assert_eq!(
            table_offences(&early_table),
            ["kui-time", "kui-time (direct from kui-table)"]
        );
        for (theme, extra) in THEMES {
            let early = with_edge(&bare, theme, "kui-time");
            assert_eq!(
                theme_offences(&early, theme, extra),
                ["kui-time"],
                "{theme}"
            );
        }
    }
    let jiff_edge = with_edge(graph, "kui-widgets", "jiff");
    assert_eq!(jiff_namers(&jiff_edge), ["kui-widgets"]);
    let tzdb_edge = with_edge(graph, "kui-dashboard", "jiff-tzdb");
    assert_eq!(jiff_namers(&tzdb_edge), ["kui-dashboard"]);
    let outside = with_edge(graph, "serde_json", "jiff");
    assert_eq!(jiff_namers(&outside), ["serde_json"]);

    let wrong = with_edge(graph, "kui-widgets", "kui-host");
    assert!(
        widgets_offences(&wrong).contains(&"kui-host".to_owned()),
        "control: the widgets' line still fails a host edge"
    );
}

/// Jiff's family is named by kui-time and Jiff's own crates alone, in the
/// workspace or not. The controls: kui-time does name jiff, and jiff names
/// another of its family (kui-time's bundled zone data comes through it).
#[test]
fn only_kui_time_names_jiff() {
    let graph = graph();
    assert!(direct(graph, "kui-time").contains("jiff"), "control");
    // Before the control below, whose lookup refuses two versions of jiff:
    // this names whoever brought a second one.
    assert_eq!(jiff_namers(graph), Vec::<String>::new());
    let jiff = &graph.edges[&package_id(graph, "jiff")];
    assert!(
        jiff.iter().any(|dep| is_jiff(&graph.names[dep])),
        "control: jiff names one of its own family"
    );
}

/// The control: the facade reaches the host and the renderer through
/// kui-app, as kui-app does, so a walk that stopped short fails here.
/// Turning off default features (`--no-default-features`) drops
/// `kui-theme-rubber` cleanly so an app that brings its own theme does not
/// pull in the default look. Its default build reaches no `kui-tokio`, and
/// `--features tokio` adds exactly that one; so does `--features tonic`
/// (F-606: it implies `tokio` and forwards to kui-tokio's `tonic`, adding
/// no direct dependency of its own; the whole tree then reaches tonic,
/// which `tokio` alone does not). With `clock` off its whole build reaches
/// no `kui-time` and no Jiff: kui-app's edge is optional, and only the
/// facade's `clock` turns it on (MT-8).
#[test]
#[allow(clippy::too_many_lines)]
fn the_facade_depends_on_exactly_the_crates_it_joins() {
    let graph = graph();
    let listed: BTreeSet<String> = FACADE_DIRECT.iter().map(|&n| n.to_owned()).collect();
    assert_eq!(
        direct(graph, "kui"),
        listed,
        "kui's normal dependencies changed; the facade only re-exports the crates it joins"
    );
    let names = reached(graph, "kui");
    assert!(
        names.contains("kui-host") && names.contains("kui-render"),
        "{names:?}"
    );

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    // The facade's normal dependencies under `extra`: its direct ones, or
    // with `whole` every one.
    let tree = |whole: bool, extra: &[&str]| -> BTreeSet<String> {
        let depth: &[&str] = if whole { &[] } else { &["--depth", "1"] };
        let output = Command::new(&cargo)
            .args([
                "tree",
                "--offline",
                "--manifest-path",
                manifest.to_str().expect("utf-8 manifest path"),
                "-p",
                "kui",
                "-e",
                "normal",
                "--prefix",
                "none",
            ])
            .args(depth)
            .args(extra)
            .output()
            .expect("run cargo tree on kui");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|&pkg| pkg != "kui")
            .map(str::to_owned)
            .collect()
    };
    let tree_for = |extra: &[&str]| tree(false, extra);
    let default_listed: BTreeSet<String> = FACADE_DIRECT_DEFAULT
        .iter()
        .map(|&n| n.to_owned())
        .collect();
    let with_default = tree_for(&[]);
    assert_eq!(
        with_default, default_listed,
        "control: kui default features must include kui-theme-rubber and kui-icons, and no \
         kui-tokio, kui-audio, kui-table or kui-data"
    );
    let mut default_plus_tokio = default_listed.clone();
    default_plus_tokio.insert("kui-tokio".to_owned());
    let with_tokio = tree_for(&["--features", "tokio"]);
    assert_eq!(
        with_tokio, default_plus_tokio,
        "kui --features tokio must add kui-tokio, and nothing else, to its default build"
    );
    let with_tonic = tree_for(&["--features", "tonic"]);
    assert_eq!(
        with_tonic, default_plus_tokio,
        "kui --features tonic must add kui-tokio, and nothing else, to its default build: \
         the gRPC stack comes through kui-tokio's own `tonic`"
    );
    let mut default_plus_audio = default_listed.clone();
    default_plus_audio.insert("kui-audio".to_owned());
    let with_audio = tree_for(&["--features", "audio"]);
    assert_eq!(
        with_audio, default_plus_audio,
        "kui --features audio must add kui-audio, and nothing else, to its default build"
    );
    let mut default_plus_table = default_listed.clone();
    default_plus_table.insert("kui-table".to_owned());
    let with_table = tree_for(&["--features", "table"]);
    assert_eq!(
        with_table, default_plus_table,
        "kui --features table must add kui-table, and nothing else, to its default build"
    );
    let mut default_plus_data = default_listed.clone();
    default_plus_data.insert("kui-data".to_owned());
    let with_data = tree_for(&["--features", "data"]);
    assert_eq!(
        with_data, default_plus_data,
        "kui --features data must add kui-data, and nothing else, to its default build"
    );
    let mut default_plus_chart = default_listed.clone();
    default_plus_chart.insert("kui-chart".to_owned());
    let with_chart = tree_for(&["--features", "chart"]);
    assert_eq!(
        with_chart, default_plus_chart,
        "kui --features chart must add kui-chart, and nothing else, to its default build"
    );
    let with_all_optional = tree_for(&["--features", "tokio,audio,table,data,chart"]);
    assert_eq!(
        with_all_optional, listed,
        "kui --features tokio,audio,table,data,chart must equal the full FACADE_DIRECT set"
    );
    assert!(
        tree(true, &["--features", "tonic"]).contains("tonic")
            && !tree(true, &["--features", "tokio"]).contains("tonic"),
        "control: kui --features tonic reaches the tonic crate, and --features tokio does not"
    );
    let no_default = tree_for(&["--no-default-features"]);
    let no_default_listed: BTreeSet<String> = FACADE_DIRECT_NO_DEFAULT
        .iter()
        .map(|&n| n.to_owned())
        .collect();
    assert_eq!(
        no_default, no_default_listed,
        "kui --no-default-features must omit kui-theme-rubber while keeping core crates"
    );
    assert!(
        !no_default.contains("kui-theme-rubber"),
        "kui --no-default-features must not reach kui-theme-rubber"
    );
    assert!(
        !no_default.contains("kui-icons"),
        "kui --no-default-features must not reach kui-icons: with no theme it names no weight"
    );
    assert!(
        !no_default.contains("kui-audio"),
        "kui --no-default-features must not reach kui-audio"
    );
    let no_clock = tree(true, &["--no-default-features"]);
    assert!(
        no_clock.contains("kui-app") && no_clock.contains("winit"),
        "control: the whole tree reaches kui-app and winit: {no_clock:?}"
    );
    assert!(
        !no_clock.contains("kui-icons"),
        "kui --no-default-features must not reach kui-icons by any path"
    );
    let clock: Vec<&String> = (no_clock.iter()).filter(|n| is_clock(n)).collect();
    assert!(
        clock.is_empty(),
        "kui --no-default-features reaches the clock's crates {clock:?}: every edge to \
         kui-time must stay optional, behind the facade's `clock` (kui-app's is)"
    );
    assert!(
        tree(true, &[]).contains("jiff"),
        "control: kui's default build (with `clock`) reaches jiff"
    );
    // The defaults but `persist`: no store and no session anywhere in the
    // tree, so an app that turns it off builds neither (the facade's
    // `tests/persist_link.rs` checks that nothing of either links, in the
    // floor's `persist-off-link` step, which reads the same features from
    // the facade's manifest).
    let stores = ["kui-persist", "kui-session"];
    let defaults = tree(true, &[]);
    assert!(
        stores.iter().all(|name| defaults.contains(*name)),
        "control: kui's default build (with `persist`) reaches kui-persist and kui-session"
    );
    let but_persist = facade_defaults_but_persist();
    for extra in [
        &["--no-default-features", "--features", but_persist.as_str()][..],
        &["--no-default-features"][..],
    ] {
        let off = tree(true, extra);
        let reached: Vec<&str> = (stores.iter().copied())
            .filter(|name| off.contains(*name))
            .collect();
        assert!(
            reached.is_empty() && off.contains("kui-app"),
            "kui {extra:?} reaches {reached:?}: every edge to kui-persist and kui-session \
             must stay optional, behind the facade's `persist` (kui-app's `session` is)"
        );
    }
}

/// The facade's default features but `persist`, as `cargo --features` takes
/// them, from its manifest's `default` list, in its order.
fn facade_defaults_but_persist() -> String {
    let package = (metadata()["packages"].as_array().expect("packages").iter())
        .find(|package| package["name"] == "kui")
        .expect("kui in metadata");
    let defaults = package["features"]["default"]
        .as_array()
        .expect("kui's default features");
    let names: Vec<&str> = (defaults.iter())
        .map(|name| name.as_str().expect("a feature name"))
        .collect();
    assert!(names.contains(&"persist"), "control: persist is a default");
    (names.into_iter())
        .filter(|&name| name != "persist")
        .collect::<Vec<_>>()
        .join(",")
}

/// `kui-audio` direct normal dependencies stay strictly `kui-types` and
/// `kui-frame`, and neither `kui-core` nor `kui-tokio` may reach `kui-audio`
/// (MT-D5 §2.1, §5 AU-1c test 7). Includes planted positive controls proving
/// a `kui-audio` edge in `kui-core` or `kui-tokio` fails the gate.
#[test]
fn kui_audio_direct_deps_and_core_tokio_isolation() {
    let graph = graph();
    let expected = BTreeSet::from(["kui-frame".to_owned(), "kui-types".to_owned()]);
    assert_eq!(
        direct(graph, "kui-audio"),
        expected,
        "kui-audio's direct normal dependencies must stay strictly kui-types and kui-frame"
    );

    let core_reached = reached(graph, "kui-core");
    assert!(
        !core_reached.contains("kui-audio"),
        "kui-core must not reach kui-audio: {core_reached:?}"
    );
    let tokio_reached = reached(graph, "kui-tokio");
    assert!(
        !tokio_reached.contains("kui-audio"),
        "kui-tokio must not reach kui-audio: {tokio_reached:?}"
    );

    // Planted positive controls: adding an edge from `kui-core` or `kui-tokio`
    // to `kui-audio` must be caught by the gate functions.
    let planted_core = with_edge(graph, "kui-core", "kui-audio");
    assert!(
        core_offences(&planted_core).contains(&"kui-audio".to_owned()),
        "control: planted kui-core -> kui-audio edge must fail core_offences"
    );
    assert!(
        kui_outside(
            &planted_core,
            &reached(&planted_core, "kui-core"),
            CORE_ALLOWED
        )
        .contains(&"kui-audio".to_owned()),
        "control: planted kui-core -> kui-audio edge must fail CORE_ALLOWED"
    );

    let planted_tokio = with_edge(graph, "kui-tokio", "kui-audio");
    assert!(
        kui_outside(
            &planted_tokio,
            &reached(&planted_tokio, "kui-tokio"),
            TOKIO_ALLOWED
        )
        .contains(&"kui-audio".to_owned()),
        "control: planted kui-tokio -> kui-audio edge must fail TOKIO_ALLOWED"
    );
}

/// Shared dependency-graph and publish-flag invariant for theme crates
/// (`kui-theme-rubber`, `kui-theme-trough`): reaches only `kui-widgets` and
/// the core closure (`THEME_RUBBER_ALLOWED`), reaches no GPU, window, host,
/// app, or `disallowed_extra` crates over normal edges, stays `publish = false`,
/// and `kui-widgets` never depends on it (not even as a dev-dependency).
fn assert_theme_crate_boundary(theme_crate: &str, disallowed_extra: &[&str]) {
    let graph = graph();
    let names = reached(graph, theme_crate);
    assert!(
        names.contains("kui-widgets") && names.contains("kui-core"),
        "control: {theme_crate} must reach kui-widgets and kui-core: {names:?}"
    );
    let found = theme_offences(graph, theme_crate, disallowed_extra);
    assert!(
        found.is_empty(),
        "{theme_crate} reached forbidden crates: {found:?}"
    );

    let theme_id = id_of(graph, theme_crate);
    let widgets_id = id_of(graph, "kui-widgets");
    let mut theme_pkg = None;
    let mut widgets_pkg = None;
    for package in metadata()["packages"].as_array().expect("packages") {
        let id = package["id"].as_str().expect("id");
        if id == theme_id {
            theme_pkg = Some(package);
        } else if id == widgets_id {
            widgets_pkg = Some(package);
        }
    }
    let theme_pkg = theme_pkg.expect("theme crate package in metadata");
    assert_eq!(
        theme_pkg["publish"].as_array().map(Vec::as_slice),
        Some(&[][..]),
        "{theme_crate} must stay publish = false"
    );
    let widgets_pkg = widgets_pkg.expect("kui-widgets package in metadata");
    for dep in widgets_pkg["dependencies"]
        .as_array()
        .expect("dependencies")
    {
        assert_ne!(
            dep["name"].as_str(),
            Some(theme_crate),
            "kui-widgets must not depend on {theme_crate} (not even dev): {dep}"
        );
    }
}

/// What a look's line finds in `graph`: each crate of `disallowed_extra`,
/// each GPU or window crate, each crate the core may not reach but the
/// widgets and the look itself, and each KUI crate outside
/// [`THEME_RUBBER_ALLOWED`] and the widgets' reach that `theme_crate`
/// reaches.
fn theme_offences(graph: &Graph, theme_crate: &str, disallowed_extra: &[&str]) -> Vec<String> {
    let names = reached(graph, theme_crate);
    let mut found = hits(graph, theme_crate, disallowed_extra);
    found.extend(names.iter().filter(|n| gpu_or_window(n)).cloned());
    found.extend(
        (CORE_FORBIDDEN.iter().copied())
            .filter(|&c| c != "kui-widgets" && c != theme_crate && names.contains(c))
            .map(str::to_owned),
    );
    found.extend(kui_above_widgets(graph, &names, THEME_RUBBER_ALLOWED));
    found
}

/// Each look and the crates its line also bars.
const THEMES: [(&str, &[&str]); 2] = [
    ("kui-theme-rubber", &[]),
    ("kui-theme-trough", &["kui-theme-rubber"]),
];

#[test]
fn kui_theme_rubber_reaches_only_widgets_and_core_closure() {
    let (theme, extra) = THEMES[0];
    assert_theme_crate_boundary(theme, extra);
}

#[test]
fn kui_theme_trough_reaches_only_widgets_and_core_closure() {
    let (theme, extra) = THEMES[1];
    assert_theme_crate_boundary(theme, extra);
}

/// kui-reference's KUI dependencies by kind, read from the manifests (the
/// graph follows normal edges only), and every other workspace crate that
/// names `kui`. Only members are read: a registry package's manifest may
/// name a registry crate called `kui`. The control: the normal and the dev
/// row must each find `kui`.
#[test]
fn the_reference_app_depends_on_kui_alone_and_nothing_else_on_kui() {
    let graph = graph();
    let mut reference: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut others = Vec::new();
    for package in metadata()["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        let id = package["id"].as_str().expect("id");
        if graph.members.get(name).map(String::as_str) != Some(id) {
            continue;
        }
        for dep in package["dependencies"].as_array().expect("dependencies") {
            let dep_name = dep["name"].as_str().expect("dependency name");
            let kind = dep["kind"].as_str().unwrap_or("normal");
            if name == "kui-reference" {
                if graph.members.contains_key(dep_name) {
                    reference
                        .entry(kind.to_owned())
                        .or_default()
                        .insert(dep_name.to_owned());
                }
            } else if dep_name == "kui" {
                others.push(format!("{name} ({kind})"));
            }
        }
    }
    let kui = BTreeSet::from(["kui".to_owned()]);
    let alone = BTreeMap::from([("dev".to_owned(), kui.clone()), ("normal".to_owned(), kui)]);
    assert_eq!(
        reference, alone,
        "kui-reference's KUI dependencies by kind: `kui` alone, normal and dev (M1 exit 1)"
    );
    assert!(
        others.is_empty(),
        "only kui-reference depends on the facade: {others:?}"
    );
}

/// The gate's own control: the host does reach winit, so a walk that found
/// nothing would fail here rather than pass the two lines above by accident.
#[test]
fn the_walk_finds_a_crate_that_is_there() {
    let names = reached(graph(), "kui-host");
    assert!(names.contains("winit"), "{names:?}");
}

/// The gate's control for the new line: `kui-app` does reach both, so a
/// walk that found nothing would fail here.
#[test]
fn the_app_reaches_the_core_and_the_host() {
    let names = reached(graph(), "kui-app");
    assert!(
        names.contains("kui-core") && names.contains("kui-host"),
        "{names:?}"
    );
}

/// `kui-app` may name `kui-widgets` only as a dev-dependency (for the
/// `theme_switch` window proof example, ADR-055 / F-397), never in its
/// normal or build closure. The control: `kui-app`'s manifest does carry
/// that dev-dependency, so a reading that found nothing fails here.
#[test]
fn the_app_reaches_widgets_as_a_dev_dependency_only() {
    let graph = graph();
    let normal = reached(graph, "kui-app");
    assert!(
        !normal.contains("kui-widgets")
            && !normal.contains("kui-theme-rubber")
            && !normal.contains("kui-theme-trough"),
        "kui-app reaches widgets/theme over normal edges: {normal:?}"
    );
    let app_id = id_of(graph, "kui-app");
    let app = metadata()["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["id"].as_str() == Some(app_id))
        .expect("kui-app package");
    for crate_name in ["kui-widgets", "kui-theme-rubber"] {
        let kinds: BTreeSet<&str> = app["dependencies"]
            .as_array()
            .expect("dependencies")
            .iter()
            .filter(|d| d["name"].as_str() == Some(crate_name))
            .map(|d| d["kind"].as_str().unwrap_or("normal"))
            .collect();
        assert_eq!(
            kinds,
            BTreeSet::from(["dev"]),
            "kui-app's {crate_name} dependency must be dev-only (F-397): {kinds:?}"
        );
    }
}

/// `kui-proofs` (F-397) is an unpublishable leaf proof package with normal
/// dependencies only: it reaches `kui-app`, `kui-widgets`, `kui-table` and
/// `kui-data` (not `kui`, `kui-oracle`, `kui-reference`, or
/// `kui-render-bench`), nothing in the workspace depends on it, and its
/// resolved feature graph activates `kui-app/metrics` without
/// `kui-core/mutants` or any `testing` feature, the table's, the data
/// layer's and the widgets' among them.
#[test]
fn kui_proofs_builds_without_testing_or_mutants_and_reaches_no_facade() {
    let graph = graph();
    let proofs_id = id_of(graph, "kui-proofs");
    let reached_names = reached(graph, "kui-proofs");
    assert!(
        reached_names.contains("kui-app")
            && reached_names.contains("kui-widgets")
            && reached_names.contains("kui-theme-rubber")
            && reached_names.contains("kui-table")
            && reached_names.contains("kui-data"),
        "control: kui-proofs must reach kui-app, kui-widgets, kui-theme-rubber, kui-table and \
         kui-data: {reached_names:?}"
    );
    for forbidden in ["kui", "kui-oracle", "kui-reference", "kui-render-bench"] {
        assert!(
            !reached_names.contains(forbidden),
            "kui-proofs must not reach {forbidden}: {reached_names:?}"
        );
    }

    let mut dependants = Vec::new();
    let mut proofs_pkg = None;
    for package in metadata()["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        let id = package["id"].as_str().expect("id");
        if graph.members.get(name).map(String::as_str) != Some(id) {
            continue;
        }
        if id == proofs_id {
            proofs_pkg = Some(package);
        } else {
            for dep in package["dependencies"].as_array().expect("dependencies") {
                if dep["name"].as_str() == Some("kui-proofs") {
                    let kind = dep["kind"].as_str().unwrap_or("normal");
                    dependants.push(format!("{name} ({kind})"));
                }
            }
        }
    }
    assert!(
        dependants.is_empty(),
        "no workspace crate may depend on kui-proofs: {dependants:?}"
    );
    let proofs_pkg = proofs_pkg.expect("kui-proofs package in metadata");
    assert_eq!(
        proofs_pkg["publish"].as_array().map(Vec::as_slice),
        Some(&[][..]),
        "kui-proofs must stay publish = false"
    );
    for dep in proofs_pkg["dependencies"].as_array().expect("dependencies") {
        assert!(
            dep["kind"].is_null(),
            "kui-proofs must have normal dependencies only (no dev/build deps): {dep}"
        );
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(cargo)
        .args([
            "tree",
            "--offline",
            "--manifest-path",
            manifest.to_str().expect("utf-8 manifest path"),
            "-p",
            "kui-proofs",
            "-e",
            "features",
            "--prefix",
            "none",
        ])
        .output()
        .expect("run cargo tree on kui-proofs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tree = String::from_utf8_lossy(&output.stdout);
    assert!(
        tree.contains("kui-app feature \"metrics\""),
        "control: kui-proofs must enable kui-app/metrics:\n{tree}"
    );
    for forbidden in [
        "kui-core feature \"mutants\"",
        "kui-app feature \"testing\"",
        "kui-render feature \"testing\"",
        "kui-host feature \"testing\"",
        "kui-table feature \"testing\"",
        "kui-data feature \"testing\"",
        "kui-widgets feature \"testing\"",
        "kui-tokio feature \"readings\"",
    ] {
        assert!(
            !tree.contains(forbidden),
            "kui-proofs must not activate {forbidden}:\n{tree}"
        );
    }
}

/// Every manifest's ask for `kui-core`'s feature `wanted`: `(package,
/// how)`, where `how` names the dependency kind (`normal`, `dev`, `build`)
/// or the feature that forwards it.
fn core_feature_asks(metadata: &Value, wanted: &str) -> Vec<(String, String)> {
    let forwarded = format!("/{wanted}");
    let mut asks = Vec::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        for dep in package["dependencies"].as_array().expect("dependencies") {
            let features = dep["features"].as_array().expect("dependency features");
            let asked = features.iter().any(|f| f.as_str() == Some(wanted));
            if dep["name"].as_str() == Some("kui-core") && asked {
                let kind = dep["kind"].as_str().unwrap_or("normal");
                asks.push((name.to_owned(), kind.to_owned()));
            }
        }
        for (feature, enables) in package["features"].as_object().expect("features") {
            let forwards = enables.as_array().expect("feature list").iter().any(|f| {
                f.as_str()
                    .is_some_and(|f| f.ends_with(&forwarded) && f.starts_with("kui-core"))
            });
            if forwards {
                asks.push((name.to_owned(), format!("feature {feature}")));
            }
        }
    }
    asks
}

/// Only a dev-dependency asks for `mutants`: no normal or build edge and
/// no feature of any package. The control: kui-app's dev-dependency does
/// ask, so a reading that found no ask at all would fail here.
#[test]
fn only_a_dev_dependency_plants_mutants() {
    let asks = core_feature_asks(metadata(), "mutants");
    assert!(
        asks.contains(&("kui-app".to_owned(), "dev".to_owned())),
        "{asks:?}"
    );
    let shipped: Vec<_> = asks.iter().filter(|(_, how)| how != "dev").collect();
    assert!(
        shipped.is_empty(),
        "mutants reach a shipped build: {shipped:?}"
    );
}

/// Only a dev-dependency asks for `counters` (the overflow counter), and
/// only a package with nothing to run asks: an example, a bench or a bin
/// builds with its package's dev-dependencies, and those are what perfcheck,
/// the timing check and window runs build. So no build that ships or
/// measures counts. The controls: kui-dashboard's dev-dependency does ask,
/// and kui-render-bench (benches and a bin) and kui-app (examples only)
/// are read as runnable.
#[test]
fn only_a_dev_dependency_counts_overflows() {
    let metadata = metadata();
    let asks = core_feature_asks(metadata, "counters");
    assert!(
        asks.contains(&("kui-dashboard".to_owned(), "dev".to_owned())),
        "{asks:?}"
    );
    let runnable = runnable_packages(metadata);
    for package in ["kui-render-bench", "kui-app"] {
        assert!(runnable.contains(package), "{package}: {runnable:?}");
    }
    let shipped: Vec<_> = asks
        .iter()
        .filter(|(package, how)| how != "dev" || runnable.contains(package.as_str()))
        .collect();
    assert!(
        shipped.is_empty(),
        "the overflow counter reaches a shipped, run or measured build: {shipped:?}"
    );
}

/// The packages with an example, a bench or a bin target.
fn runnable_packages(metadata: &Value) -> BTreeSet<String> {
    let mut runnable = BTreeSet::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let runs = package["targets"]
            .as_array()
            .expect("targets")
            .iter()
            .flat_map(|target| target["kind"].as_array().expect("target kinds"))
            .any(|kind| matches!(kind.as_str(), Some("example" | "bench" | "bin")));
        if runs {
            runnable.insert(package["name"].as_str().expect("name").to_owned());
        }
    }
    runnable
}

/// Whether `name` is a GPU or window crate, or any objc2 crate: AppKit
/// comes only through objc2, and a leaf that wants another Apple framework
/// (CoreText, say) changes this gate first. The list names crates; the exact
/// lists in [`LEAF_DIRECT`] catch one it misses.
fn gpu_or_window(name: &str) -> bool {
    matches!(name, "wgpu" | "naga" | "winit" | "raw-window-handle")
        || name.starts_with("wgpu-")
        || name.starts_with("objc2")
}

/// The KUI crates among `names` that `allowed` does not list.
fn kui_outside(graph: &Graph, names: &BTreeSet<String>, allowed: &[&str]) -> Vec<String> {
    names
        .iter()
        .filter(|name| graph.members.contains_key(*name) && !allowed.contains(&name.as_str()))
        .cloned()
        .collect()
}

/// The control: kui-text reaches `roxmltree` three edges down (through
/// `fontdb` and `fontconfig-parser`), so a walk that stopped short would
/// fail here.
#[test]
fn leaf_crates_reach_only_the_kui_crates_below_them_and_no_gpu_or_window_crate() {
    let graph = graph();
    let text = reached(graph, "kui-text");
    assert!(
        text.contains("roxmltree"),
        "kui-text does not reach roxmltree through fontdb; the walk stops short: {text:?}"
    );
    let offenders = leaf_offences(graph);
    assert!(
        offenders.is_empty(),
        "leaf crates reach crates they must never depend on (normal dependencies, \
         transitively):\n{}",
        offenders.join("\n")
    );
}

/// What the leaves' reach line finds in `graph`: each KUI crate outside a
/// leaf's [`LEAVES`] row, and each GPU or window crate, that it reaches.
fn leaf_offences(graph: &Graph) -> Vec<String> {
    let mut offenders = Vec::new();
    for (leaf, allowed) in LEAVES {
        let names = reached(graph, leaf);
        let gpu = names.iter().filter(|name| gpu_or_window(name)).cloned();
        for name in kui_outside(graph, &names, allowed).into_iter().chain(gpu) {
            offenders.push(format!("{leaf} -> {name}"));
        }
    }
    offenders
}

/// What the leaves' direct line finds in `graph`: each leaf whose direct
/// normal dependencies differ from its [`LEAF_DIRECT`] row.
fn leaf_direct_changes(graph: &Graph) -> Vec<String> {
    let mut changed = Vec::new();
    for (leaf, listed) in LEAF_DIRECT {
        let direct = direct(graph, leaf);
        let listed: BTreeSet<String> = listed.iter().map(|&n| n.to_owned()).collect();
        let added: Vec<_> = direct.difference(&listed).collect();
        let dropped: Vec<_> = listed.difference(&direct).collect();
        if !added.is_empty() || !dropped.is_empty() {
            changed.push(format!("{leaf}: added {added:?}, dropped {dropped:?}"));
        }
    }
    changed
}

/// `kui-locale` is a leaf that depends on nothing, and the core reaches it.
/// The controls: the core names it, and planted edges from it fail its
/// rows: one to `kui-types` both lines (its reach and its direct list),
/// one to `smallvec`, no KUI crate, the direct list alone.
#[test]
fn kui_locale_is_a_leaf_that_depends_on_nothing() {
    let graph = graph();
    assert!(
        direct(graph, "kui-core").contains("kui-locale"),
        "control: the core names kui-locale"
    );
    assert_eq!(direct(graph, "kui-locale"), BTreeSet::new());
    assert_eq!(leaf_offences(graph), Vec::<String>::new());
    assert_eq!(leaf_direct_changes(graph), Vec::<String>::new());

    let kui = with_edge(graph, "kui-locale", "kui-types");
    assert_eq!(leaf_offences(&kui), ["kui-locale -> kui-types"]);
    assert_eq!(
        leaf_direct_changes(&kui),
        [r#"kui-locale: added ["kui-types"], dropped []"#]
    );
    let other = with_edge(graph, "kui-locale", "smallvec");
    assert_eq!(leaf_offences(&other), Vec::<String>::new());
    assert_eq!(
        leaf_direct_changes(&other),
        [r#"kui-locale: added ["smallvec"], dropped []"#]
    );
}

/// `kui-sync` is a leaf that depends on nothing, and the core reaches it.
/// The controls: the core names it, and planted edges from it fail its
/// rows: one to `kui-types` both lines (its reach and its direct list),
/// one to `smallvec`, no KUI crate, the direct list alone.
#[test]
fn kui_sync_is_a_leaf_that_depends_on_nothing() {
    let graph = graph();
    assert!(
        direct(graph, "kui-core").contains("kui-sync"),
        "control: the core names kui-sync"
    );
    assert_eq!(direct(graph, "kui-sync"), BTreeSet::new());
    assert_eq!(leaf_offences(graph), Vec::<String>::new());
    assert_eq!(leaf_direct_changes(graph), Vec::<String>::new());

    let kui = with_edge(graph, "kui-sync", "kui-types");
    assert_eq!(leaf_offences(&kui), ["kui-sync -> kui-types"]);
    assert_eq!(
        leaf_direct_changes(&kui),
        [r#"kui-sync: added ["kui-types"], dropped []"#]
    );
    let other = with_edge(graph, "kui-sync", "smallvec");
    assert_eq!(leaf_offences(&other), Vec::<String>::new());
    assert_eq!(
        leaf_direct_changes(&other),
        [r#"kui-sync: added ["smallvec"], dropped []"#]
    );
}

/// `kui-icons` is a leaf over the plain data, and the widgets never reach
/// it. The controls: planted edges from it fail its rows, one to
/// `kui-text` both lines (its reach and its direct list), one to
/// `smallvec`, no KUI crate, the direct list alone; and a planted
/// `kui-widgets -> kui-icons` edge fails the widgets' line.
#[test]
fn kui_icons_is_a_leaf_over_the_plain_data() {
    let graph = graph();
    assert_eq!(
        direct(graph, "kui-icons"),
        BTreeSet::from(["kui-types".to_owned()])
    );
    assert_eq!(leaf_offences(graph), Vec::<String>::new());
    assert_eq!(leaf_direct_changes(graph), Vec::<String>::new());

    let kui = with_edge(graph, "kui-icons", "kui-text");
    assert_eq!(leaf_offences(&kui), ["kui-icons -> kui-text"]);
    assert_eq!(
        leaf_direct_changes(&kui),
        [r#"kui-icons: added ["kui-text"], dropped []"#]
    );
    let other = with_edge(graph, "kui-icons", "smallvec");
    assert_eq!(leaf_offences(&other), Vec::<String>::new());
    assert_eq!(
        leaf_direct_changes(&other),
        [r#"kui-icons: added ["smallvec"], dropped []"#]
    );

    assert_eq!(widgets_offences(graph), Vec::<String>::new());
    let widgets = with_edge(graph, "kui-widgets", "kui-icons");
    assert_eq!(widgets_offences(&widgets), ["kui-icons"]);
}

/// The facade names no icon weight of its own (F-1070): in its default
/// build kui-icons is on with exactly the weights its default theme names
/// (Soft Rubber's `bold`), as under every feature, and with no default
/// feature it is not in the tree. A workspace test run turns every weight on, so only the resolved
/// tree of the facade alone can see this. The control: the default tree
/// names kui-icons' `bold`, so a reading that found no feature fails.
#[test]
fn the_facade_links_only_its_themes_icon_weights() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    // The lines of the facade's feature tree under `extra`.
    let tree = |extra: &[&str]| -> Vec<String> {
        let output = Command::new(&cargo)
            .args([
                "tree",
                "--offline",
                "--manifest-path",
                manifest.to_str().expect("utf-8 manifest path"),
                "-p",
                "kui",
                "-e",
                "normal,features",
                "--prefix",
                "none",
            ])
            .args(extra)
            .output()
            .expect("run cargo tree on kui");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect()
    };
    let weights = |lines: &[String]| -> BTreeSet<String> {
        lines
            .iter()
            .filter_map(|line| line.strip_prefix("kui-icons feature \""))
            .filter_map(|rest| rest.split('"').next())
            .map(str::to_owned)
            .collect()
    };
    let default = tree(&[]);
    assert_eq!(
        weights(&default),
        BTreeSet::from(["bold".to_owned()]),
        "kui's default build must link kui-icons with its theme's weights alone"
    );
    assert_eq!(
        weights(&tree(&["--all-features"])),
        BTreeSet::from(["bold".to_owned()]),
        "no other facade feature may turn on an icon weight"
    );
    let no_default = tree(&["--no-default-features"]);
    assert!(
        !no_default.iter().any(|line| line.starts_with("kui-icons ")),
        "kui --no-default-features must not reach kui-icons"
    );
}

/// Every workspace member's normal dependency on kui-icons names a weight,
/// but the facade's, which is optional and rides on its theme feature:
/// with no weight kui-icons does not build, and the crate's guard lets a
/// lint through (`clippy`), so the per-package lint step would not see a
/// member that named none. The controls: the facade's line is found, and
/// a planted member with a weightless line is caught.
#[test]
fn every_member_line_on_kui_icons_names_a_weight() {
    let weightless = |metadata: &Value| -> Vec<String> {
        let mut found = Vec::new();
        for package in metadata["packages"].as_array().expect("packages") {
            let name = package["name"].as_str().expect("name");
            for dep in package["dependencies"].as_array().expect("dependencies") {
                let normal = dep["kind"].is_null();
                let named = dep["features"]
                    .as_array()
                    .is_some_and(|features| !features.is_empty());
                if dep["name"].as_str() == Some("kui-icons") && normal && !named {
                    let optional = dep["optional"].as_bool() == Some(true);
                    found.push(format!(
                        "{name}{}",
                        if optional { " (optional)" } else { "" }
                    ));
                }
            }
        }
        found.sort();
        found
    };
    let metadata = metadata();
    assert_eq!(
        weightless(metadata),
        ["kui (optional)"],
        "a member depends on kui-icons with no weight; only the facade may, beside its theme"
    );
    let mut planted = metadata.clone();
    planted["packages"]
        .as_array_mut()
        .expect("packages")
        .iter_mut()
        .find(|p| p["name"] == "kui-widgets")
        .expect("kui-widgets")["dependencies"]
        .as_array_mut()
        .expect("dependencies")
        .push(serde_json::json!({ "name": "kui-icons", "kind": null, "features": [] }));
    assert_eq!(weightless(&planted), ["kui (optional)", "kui-widgets"]);
}

#[test]
fn leaf_crates_depend_on_exactly_their_lists() {
    let graph = graph();
    let changed = leaf_direct_changes(graph);
    assert!(
        changed.is_empty(),
        "leaf crates' normal dependencies changed. Check each added crate against the \
         leaf rule (no GPU, window or Apple framework crate, directly or through its own \
         dependencies), then update LEAF_DIRECT in this file:\n{}",
        changed.join("\n")
    );
}

#[test]
fn renderer_crates_reach_only_their_kui_crates() {
    let graph = graph();
    let mut offenders = Vec::new();
    for (renderer, allowed) in RENDERERS {
        let names = reached(graph, renderer);
        assert!(
            names.contains("wgpu"),
            "{renderer} does not reach wgpu in the resolved graph; the gate would check \
             nothing"
        );
        for name in kui_outside(graph, &names, allowed) {
            offenders.push(format!("{renderer} -> {name}"));
        }
    }
    // The renderer itself opens no window (it reaches `raw-window-handle`
    // only through wgpu's surface API); the bench's window crates come
    // through kui-host and first light (`tests/headless.rs` there).
    if reached(graph, "kui-render").contains("winit") {
        offenders.push("kui-render -> winit".to_owned());
    }
    assert!(
        offenders.is_empty(),
        "renderer crates reach crates they must never depend on (normal dependencies, \
         transitively):\n{}",
        offenders.join("\n")
    );
}

/// The bench links kui-app, and turns on the renderer's `metrics`, for
/// first-light's glyph read only: its default build and its plain
/// `first-light` build (every first-light arm that is not a glyph read)
/// resolve without either, so their binaries stay what they were. The
/// controls: both walks reach wgpu (a walk that stopped short fails), and
/// `first-light-glyphs` does reach kui-app and `metrics`.
#[test]
fn the_renderer_bench_links_kui_app_only_for_the_glyph_read() {
    for (build, features) in [
        ("default", &[][..]),
        (
            "first-light",
            &["--features", "kui-render-bench/first-light"][..],
        ),
    ] {
        let metadata = read_metadata(features);
        let names = reached(&build_graph(&metadata), "kui-render-bench");
        assert!(names.contains("wgpu"), "{build}: {names:?}");
        assert!(
            !names.contains("kui-app"),
            "the bench's {build} build links kui-app"
        );
        assert!(
            !features_of(&metadata, "kui-render").contains("metrics"),
            "the bench's {build} build turns on the renderer's metrics"
        );
    }
    let metadata = read_metadata(&["--features", "kui-render-bench/first-light-glyphs"]);
    assert!(reached(&build_graph(&metadata), "kui-render-bench").contains("kui-app"));
    assert!(features_of(&metadata, "kui-render").contains("metrics"));
}

/// The resolved features of the workspace's `name` in `metadata`.
fn features_of<'a>(metadata: &'a Value, name: &str) -> BTreeSet<&'a str> {
    let id = (metadata["packages"].as_array().expect("packages").iter())
        .find(|p| p["name"] == name && p["source"].is_null())
        .and_then(|p| p["id"].as_str())
        .expect("a workspace package");
    let node = (metadata["resolve"]["nodes"].as_array())
        .expect("resolve graph")
        .iter()
        .find(|n| n["id"] == id)
        .expect("a resolved node");
    (node["features"].as_array().expect("features").iter())
        .filter_map(Value::as_str)
        .collect()
}

#[test]
fn kui_oracle_reaches_only_records_types_and_no_gpu() {
    let graph = graph();
    let names = reached(graph, "kui-oracle");
    assert!(
        names.contains("tiny-skia"),
        "kui-oracle does not reach tiny-skia in the resolved graph; the gate would check \
         nothing"
    );
    let gpu = names.iter().filter(|name| gpu_or_window(name)).cloned();
    let offenders: Vec<String> = kui_outside(graph, &names, ORACLE_ALLOWED)
        .into_iter()
        .chain(gpu)
        .collect();
    assert!(
        offenders.is_empty(),
        "kui-oracle reaches crates it must never depend on (normal dependencies, \
         transitively): {offenders:?}"
    );
}

#[test]
fn no_frame_path_crate_reaches_the_runtime() {
    let graph = graph();
    for root in NO_RUNTIME {
        assert_reaches_none(graph, root, RUNTIME_CRATES);
    }
    let mut futures = Vec::new();
    for root in NO_FUTURES {
        let names = reached(graph, root);
        futures.extend(
            names
                .iter()
                .filter(|name| name.starts_with("futures"))
                .map(|name| format!("{root} -> {name}")),
        );
    }
    assert!(
        futures.is_empty(),
        "crates that must stay free of futures-* reach it: {futures:?}"
    );
}

/// The control for the line above: kui-tokio does reach every runtime crate
/// but itself and `futures-core`, so a walk that found nothing fails here.
#[test]
fn kui_tokio_reaches_the_runtime_and_only_the_core_closure() {
    let graph = graph();
    let names = reached(graph, "kui-tokio");
    for runtime in ["tokio", "tokio-util", "futures-core"] {
        assert!(
            names.contains(runtime),
            "kui-tokio reaches no {runtime}: {names:?}"
        );
    }
    let gpu = names.iter().filter(|name| gpu_or_window(name)).cloned();
    let offenders: Vec<String> = kui_outside(graph, &names, TOKIO_ALLOWED)
        .into_iter()
        .chain(gpu)
        .collect();
    assert!(
        offenders.is_empty(),
        "kui-tokio reaches crates it must never depend on (normal dependencies, \
         transitively): {offenders:?}"
    );
}

#[test]
fn kui_tokio_depends_on_exactly_its_list() {
    let direct = direct(graph(), "kui-tokio");
    let listed: BTreeSet<String> = TOKIO_DIRECT.iter().map(|&n| n.to_owned()).collect();
    assert_eq!(
        direct, listed,
        "kui-tokio's normal dependencies changed. Check each added crate against the \
         async edge's line (no GPU, window, host or app crate, and nothing that runs on \
         the frame path), then update TOKIO_DIRECT in this file"
    );
}

/// The data worker reaches the core and the core's closure, and no other
/// KUI crate and no GPU or window crate. The control: it reaches the core
/// and the lock crate, so a walk that found nothing fails here.
#[test]
fn kui_data_reaches_only_the_core_closure() {
    let graph = graph();
    let names = reached(graph, "kui-data");
    for needed in ["kui-core", "kui-sync"] {
        assert!(
            names.contains(needed),
            "kui-data reaches no {needed}: {names:?}"
        );
    }
    let gpu = names.iter().filter(|name| gpu_or_window(name)).cloned();
    let offenders: Vec<String> = kui_outside(graph, &names, DATA_ALLOWED)
        .into_iter()
        .chain(gpu)
        .collect();
    assert!(
        offenders.is_empty(),
        "kui-data reaches crates it must never depend on (normal dependencies, \
         transitively): {offenders:?}"
    );
}

#[test]
fn kui_data_depends_on_exactly_its_list() {
    let direct = direct(graph(), "kui-data");
    let listed: BTreeSet<String> = DATA_DIRECT.iter().map(|&n| n.to_owned()).collect();
    assert_eq!(
        direct, listed,
        "kui-data's normal dependencies changed. Check each added crate against the \
         data worker's line (no widget, window, GPU, host or app crate, and no async \
         runtime), then update DATA_DIRECT in this file"
    );
}

/// The line above reads every feature on; this one reads kui-tokio's own
/// manifest and its default build: `tonic` (with hyper, h2 and tower) is
/// optional, and no default feature reaches it, so an app that enables
/// kui's `tokio` gets no gRPC stack it did not ask for. The default build
/// unifies every member's normal and dev edges, so this also fails when a
/// member's dependency on kui turns on the facade's `tonic` (F-606), and
/// its message names that member and its edge (F-616). The control: the
/// facade's own `tonic` asks for kui-tokio's, so a reading of the asks that
/// found nothing fails here.
#[test]
fn kui_tokio_takes_tonic_only_under_its_feature() {
    let package = (metadata()["packages"].as_array().expect("packages").iter())
        .find(|p| p["name"] == "kui-tokio" && p["source"].is_null())
        .expect("kui-tokio");
    let normal: Vec<&Value> = (package["dependencies"].as_array())
        .expect("dependencies")
        .iter()
        .filter(|d| d["name"] == "tonic" && d["kind"].is_null())
        .collect();
    assert!(
        !normal.is_empty() && normal.iter().all(|d| d["optional"] == true),
        "kui-tokio's tonic must be an optional normal dependency: {normal:?}"
    );
    assert!(
        feature_asks(metadata(), "kui-tokio", "tonic")
            .contains(&("kui".to_owned(), "feature tonic".to_owned())),
        "control: the facade's `tonic` asks for kui-tokio's"
    );
    let defaults = build_graph(&read_metadata(&[]));
    assert!(
        !direct(&defaults, "kui-tokio").contains("tonic"),
        "kui-tokio's default build reaches tonic: its own default features, a \
         member that asks for it, or a member that turns on the facade's `tonic`. \
         The asks for kui-tokio's tonic: {:?}; for the facade's: {:?} (kui's \
         `feature tonic` and `target tonic`, and kui-tokio's `target \
         link_tonic`, are always there: look past them)",
        feature_asks(metadata(), "kui-tokio", "tonic"),
        feature_asks(metadata(), "kui", "tonic")
    );
}

/// Every ask for `krate`'s `feature`: `(package, how)`, where `how` names
/// a dependency edge on `krate` that lists it, a feature that enables it
/// (`krate/feature`, `krate?/feature`, the same by the name the package
/// gives a renamed `krate`, or one of `krate`'s own features naming it), or
/// one of `krate`'s targets whose required-features name it. kui-tokio's
/// `readings` (S2), kui-types' `metrics` (F-584), kui-frame's `metrics`
/// (F-807), the facade's `tonic` (F-616) and kui-audio's `testing`
/// (F-1033) are read with it.
fn feature_asks(metadata: &Value, krate: &str, feature: &str) -> Vec<(String, String)> {
    let mut asks = Vec::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        // What this package's features call `krate`.
        let mut called = vec![krate];
        for dep in package["dependencies"].as_array().expect("dependencies") {
            if dep["name"].as_str() != Some(krate) {
                continue;
            }
            called.extend(dep["rename"].as_str());
            let features = dep["features"].as_array().expect("dependency features");
            if features.iter().any(|f| f.as_str() == Some(feature)) {
                let kind = dep["kind"].as_str().unwrap_or("normal");
                asks.push((name.to_owned(), format!("{kind} dependency")));
            }
        }
        for (own, enables) in package["features"].as_object().expect("features") {
            let asks_for = enables.as_array().expect("feature list").iter().any(|f| {
                let f = f.as_str().expect("a feature's name");
                (name == krate && f == feature)
                    || f.split_once('/').is_some_and(|(dep, of_dep)| {
                        of_dep == feature && called.contains(&dep.trim_end_matches('?'))
                    })
            });
            if asks_for {
                asks.push((name.to_owned(), format!("feature {own}")));
            }
        }
        if name != krate {
            continue;
        }
        for target in package["targets"].as_array().expect("targets") {
            let required = target["required-features"].as_array();
            if required.is_some_and(|r| r.iter().any(|f| f.as_str() == Some(feature))) {
                let target = target["name"].as_str().expect("target name");
                asks.push((name.to_owned(), format!("target {target}")));
            }
        }
    }
    asks
}

/// Each way a manifest can ask for a feature is read, a renamed
/// dependency's among them, and another crate's feature of that name is not.
#[test]
fn a_feature_is_asked_for_in_every_form_a_manifest_has() {
    let dep = |name: &str, rename: Option<&str>, kind: Option<&str>, features: &[&str]| {
        serde_json::json!({
            "name": name, "rename": rename, "kind": kind, "features": features
        })
    };
    let package = |name: &str, deps: Vec<Value>, features: Value| {
        serde_json::json!({
            "name": name, "dependencies": deps, "features": features, "targets": []
        })
    };
    let metadata = serde_json::json!({ "packages": [
        package("k", vec![], serde_json::json!({ "f": [], "default": ["f"] })),
        package("edge", vec![dep("k", None, Some("dev"), &["f"])], serde_json::json!({})),
        package(
            "slash",
            vec![dep("k", None, None, &[])],
            serde_json::json!({ "a": ["k/f"], "b": ["k?/f"], "c": ["k/g", "f", "dep:k"] }),
        ),
        package(
            "renamed",
            vec![dep("k", Some("r"), None, &[]), dep("other", Some("o"), None, &["f"])],
            serde_json::json!({ "a": ["r/f"], "b": ["r?/f"], "c": ["o/f"] }),
        ),
    ] });
    let asks: Vec<(String, String)> = feature_asks(&metadata, "k", "f");
    let asks: Vec<(&str, &str)> = asks.iter().map(|(p, how)| (&**p, &**how)).collect();
    assert_eq!(
        asks,
        [
            ("k", "feature default"),
            ("edge", "dev dependency"),
            ("slash", "feature a"),
            ("slash", "feature b"),
            ("renamed", "feature a"),
            ("renamed", "feature b"),
        ]
    );
}

/// kui-tokio's `readings` is asked for only by its readings test (S2). The
/// controls: kui-tokio declares the feature with nothing behind it, and the
/// readings test requires it, so a reading that found neither fails here.
#[test]
fn only_the_readings_test_asks_for_the_readings_hook() {
    let package = metadata()["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"].as_str() == Some("kui-tokio"))
        .expect("kui-tokio in metadata");
    assert_eq!(
        package["features"]["readings"].as_array().map(Vec::len),
        Some(0),
        "control: kui-tokio declares `readings`, enabling nothing"
    );
    let asks = feature_asks(metadata(), "kui-tokio", "readings");
    assert_eq!(
        asks,
        [("kui-tokio".to_owned(), "target readings".to_owned())],
        "only kui-tokio's readings test may ask for its `readings` feature"
    );
}

/// kui-types' `metrics` (the held-wake exits, F-584) is asked for only by
/// kui-host's `metrics`. The controls: kui-types declares the feature with
/// nothing behind it, and kui-host's `metrics` does ask, so a reading that
/// found neither fails here.
#[test]
fn only_the_hosts_metrics_counts_held_wakes_by_exit() {
    let package = metadata()["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"].as_str() == Some("kui-types"))
        .expect("kui-types in metadata");
    assert_eq!(
        package["features"]["metrics"].as_array().map(Vec::len),
        Some(0),
        "control: kui-types declares `metrics`, enabling nothing"
    );
    assert_eq!(
        feature_asks(metadata(), "kui-types", "metrics"),
        [("kui-host".to_owned(), "feature metrics".to_owned())],
        "only kui-host's `metrics` may ask for kui-types' `metrics`"
    );
}

/// kui-frame's `metrics` (what each of the pacer's readings was read with,
/// F-807) is asked for only by kui-host's `metrics`. The controls: kui-frame
/// declares the feature with nothing behind it, and kui-host's `metrics`
/// does ask, so a reading that found neither fails here.
#[test]
fn only_the_hosts_metrics_asks_for_the_pacers_reading_context() {
    let package = metadata()["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"].as_str() == Some("kui-frame"))
        .expect("kui-frame in metadata");
    assert_eq!(
        package["features"]["metrics"].as_array().map(Vec::len),
        Some(0),
        "control: kui-frame declares `metrics`, enabling nothing"
    );
    assert_eq!(
        feature_asks(metadata(), "kui-frame", "metrics"),
        [("kui-host".to_owned(), "feature metrics".to_owned())],
        "only kui-host's `metrics` may ask for kui-frame's `metrics`"
    );
}

#[test]
fn kui_counters_has_no_dependencies() {
    let graph = graph();
    let direct = direct(graph, "kui-counters");
    assert!(
        direct.is_empty(),
        "kui-counters gained normal dependencies {direct:?}; it must reach nothing, so the \
         counters outlive whatever they measure"
    );
    // The renderer bench reaches it, so the graph read is the real one.
    assert!(reached(graph, "kui-render-bench").contains("kui-counters"));
}

/// The dev bundle tool's direct normal dependencies: exactly these. It reads
/// `cargo metadata` and cargo's build messages as JSON; everything else is
/// std and macOS's own tools (`crates/kui-bundle/Cargo.toml`).
const BUNDLE_DIRECT: &[&str] = &["serde_json"];

/// What the dev bundle tool's line finds in `graph`: each KUI crate and each
/// GPU, window or objc2 crate that `kui-bundle` reaches.
fn bundle_offences(graph: &Graph) -> Vec<String> {
    reached(graph, "kui-bundle")
        .into_iter()
        .filter(|name| graph.members.contains_key(name) || gpu_or_window(name))
        .collect()
}

/// Each workspace member of `metadata` that names `kui-bundle` as a
/// dependency of any kind: `package (kind)`. Read from the manifests, since
/// the graph follows normal edges only.
fn bundle_dependants(metadata: &Value, graph: &Graph) -> Vec<String> {
    let mut found = Vec::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        let id = package["id"].as_str().expect("id");
        if graph.members.get(name).map(String::as_str) != Some(id) {
            continue;
        }
        for dep in package["dependencies"].as_array().expect("dependencies") {
            if dep["name"].as_str() == Some("kui-bundle") {
                let kind = dep["kind"].as_str().unwrap_or("normal");
                found.push(format!("{name} ({kind})"));
            }
        }
    }
    found
}

/// kui-bundle is a tool, not a library any program links: its own exact
/// list, no KUI, GPU or window crate in its closure, and no dependant. The
/// controls: planted edges to the core and to winit are found, and so is a
/// planted dev-dependency on the tool.
#[test]
fn kui_bundle_is_a_tool_that_no_crate_depends_on() {
    let graph = graph();
    let listed: BTreeSet<String> = BUNDLE_DIRECT.iter().map(|&n| n.to_owned()).collect();
    assert_eq!(
        direct(graph, "kui-bundle"),
        listed,
        "kui-bundle's normal dependencies changed: check the new one keeps the tool off every \
         KUI, GPU and window crate, then update BUNDLE_DIRECT"
    );
    let offences = bundle_offences(graph);
    assert!(offences.is_empty(), "kui-bundle reaches {offences:?}");
    for planted in ["kui-core", "winit"] {
        assert!(
            bundle_offences(&with_edge(graph, "kui-bundle", planted)).contains(&planted.to_owned()),
            "a planted kui-bundle -> {planted} edge was not found"
        );
    }

    let dependants = bundle_dependants(metadata(), graph);
    assert!(
        dependants.is_empty(),
        "no workspace crate may depend on kui-bundle: {dependants:?}"
    );
    let mut planted = metadata().clone();
    let reference = planted["packages"]
        .as_array_mut()
        .expect("packages")
        .iter_mut()
        .find(|p| p["name"] == "kui-reference")
        .expect("kui-reference in metadata");
    reference["dependencies"]
        .as_array_mut()
        .expect("dependencies")
        .push(serde_json::json!({ "name": "kui-bundle", "kind": "dev" }));
    assert_eq!(
        bundle_dependants(&planted, graph),
        ["kui-reference (dev)"],
        "a planted dev-dependency on kui-bundle was not found"
    );
}

/// The stores' direct normal dependencies: exactly these. A stored type's
/// traits come from serde, the file format from serde_json; everything
/// else is std (`crates/kui-persist/Cargo.toml`).
const PERSIST_DIRECT: &[&str] = &["serde", "serde_json"];

/// The workspace crates that may depend on `kui-persist`, as any kind of
/// dependency: the session (a kui-persist store), the app (which wires the
/// exit flush and the data folder) and the facade.
const PERSIST_DEPENDANTS: &[&str] = &["kui", "kui-app", "kui-session"];

/// What the stores' line finds in `graph`: each KUI crate, each GPU, window
/// or objc2 crate, each async runtime crate and `libc` that `kui-persist`
/// reaches.
fn persist_offences(graph: &Graph) -> Vec<String> {
    reached(graph, "kui-persist")
        .into_iter()
        .filter(|name| {
            graph.members.contains_key(name)
                || gpu_or_window(name)
                || RUNTIME_CRATES.contains(&name.as_str())
                || name == "libc"
        })
        .collect()
}

/// Each workspace member of `metadata` that names `kui-persist` as a
/// dependency of any kind and is not in [`PERSIST_DEPENDANTS`]:
/// `package (kind)`. kui-persist's own development dependency on itself
/// (its tests build with its `testing` feature) is not a dependant.
fn persist_dependants_outside(metadata: &Value, graph: &Graph) -> Vec<String> {
    dependants_outside(metadata, graph, "kui-persist", PERSIST_DEPENDANTS)
}

/// Each workspace member of `metadata` that names `krate` as a dependency
/// of any kind and is not in `allowed`: `package (kind)`. `krate`'s own
/// development dependency on itself is not a dependant.
fn dependants_outside(
    metadata: &Value,
    graph: &Graph,
    krate: &str,
    allowed: &[&str],
) -> Vec<String> {
    let mut found = Vec::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        let id = package["id"].as_str().expect("id");
        if graph.members.get(name).map(String::as_str) != Some(id)
            || allowed.contains(&name)
            || name == krate
        {
            continue;
        }
        for dep in package["dependencies"].as_array().expect("dependencies") {
            if dep["name"].as_str() == Some(krate) {
                let kind = dep["kind"].as_str().unwrap_or("normal");
                found.push(format!("{name} ({kind})"));
            }
        }
    }
    found
}

/// kui-persist stays a std-and-serde leaf that only the session, the app and
/// the facade use. The controls: planted edges to a KUI crate, a window
/// crate, the runtime and libc are each found, and so is a planted
/// dependency on it from a crate outside its list.
#[test]
fn kui_persist_is_a_serde_leaf_only_the_session_app_and_facade_use() {
    let graph = graph();
    let listed: BTreeSet<String> = PERSIST_DIRECT.iter().map(|&n| n.to_owned()).collect();
    assert_eq!(
        direct(graph, "kui-persist"),
        listed,
        "kui-persist's normal dependencies changed: check the new one keeps it off every KUI, \
         GPU, window, runtime and libc crate, then update PERSIST_DIRECT"
    );
    let offences = persist_offences(graph);
    assert!(offences.is_empty(), "kui-persist reaches {offences:?}");
    for planted in ["kui-types", "winit", "tokio", "libc"] {
        assert!(
            persist_offences(&with_edge(graph, "kui-persist", planted))
                .contains(&planted.to_owned()),
            "a planted kui-persist -> {planted} edge was not found"
        );
    }

    let outside = persist_dependants_outside(metadata(), graph);
    assert!(
        outside.is_empty(),
        "only {PERSIST_DEPENDANTS:?} may depend on kui-persist: {outside:?}"
    );
    let mut planted = metadata().clone();
    let reference = planted["packages"]
        .as_array_mut()
        .expect("packages")
        .iter_mut()
        .find(|p| p["name"] == "kui-reference")
        .expect("kui-reference in metadata");
    reference["dependencies"]
        .as_array_mut()
        .expect("dependencies")
        .push(serde_json::json!({ "name": "kui-persist", "kind": "dev" }));
    assert_eq!(
        persist_dependants_outside(&planted, graph),
        ["kui-reference (dev)"],
        "a planted dev-dependency on kui-persist was not found"
    );
}

/// The packages `kui-app`'s normal build reaches with `extra` cargo
/// arguments (`cargo tree`, offline).
fn app_tree(extra: &[&str]) -> BTreeSet<String> {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(&cargo)
        .args([
            "tree",
            "--offline",
            "--manifest-path",
            manifest.to_str().expect("utf-8 manifest path"),
            "-p",
            "kui-app",
            "-e",
            "normal",
            "--prefix",
            "none",
        ])
        .args(extra)
        .output()
        .expect("run cargo tree on kui-app");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(str::to_owned)
        .collect()
}

/// kui-app reaches kui-persist and kui-session only through its `session`
/// feature (design 1.12 §8, its two arms; §3.7 for the session): its
/// default build reaches neither, so an app that keeps no store builds
/// none. The controls: the default walk does reach kui-app's own
/// dependencies, and `--features session` reaches both.
#[test]
fn kui_app_reaches_kui_persist_only_through_session() {
    let default = app_tree(&[]);
    assert!(
        default.contains("kui-host") && default.contains("winit"),
        "control: the walk reaches kui-app's own dependencies: {default:?}"
    );
    for store in ["kui-persist", "kui-session"] {
        assert!(
            !default.contains(store),
            "kui-app's default build reaches {store}: keep its edge optional, behind `session`"
        );
    }
    let session = app_tree(&["--features", "session"]);
    for store in ["kui-persist", "kui-session"] {
        assert!(
            session.contains(store),
            "control: kui-app --features session reaches {store}"
        );
    }
}

/// The workspace crates that may depend on `kui-session`, as any kind of
/// dependency: the app, which reads the displays and applies the
/// placement (design 1.12 §3.7).
const SESSION_DEPENDANTS: &[&str] = &["kui-app"];

/// Only the app depends on kui-session. The control: a planted
/// dev-dependency on it from a crate outside the list is found.
#[test]
fn only_the_app_depends_on_kui_session() {
    let graph = graph();
    let outside = dependants_outside(metadata(), graph, "kui-session", SESSION_DEPENDANTS);
    assert!(
        outside.is_empty(),
        "only {SESSION_DEPENDANTS:?} may depend on kui-session: {outside:?}"
    );
    let mut planted = metadata().clone();
    let reference = planted["packages"]
        .as_array_mut()
        .expect("packages")
        .iter_mut()
        .find(|p| p["name"] == "kui-reference")
        .expect("kui-reference in metadata");
    reference["dependencies"]
        .as_array_mut()
        .expect("dependencies")
        .push(serde_json::json!({ "name": "kui-session", "kind": "dev" }));
    assert_eq!(
        dependants_outside(&planted, graph, "kui-session", SESSION_DEPENDANTS),
        ["kui-reference (dev)"],
        "a planted dev-dependency on kui-session was not found"
    );
}

/// The session's direct normal dependencies: exactly these. It is one
/// kui-persist store; its types and its entry-by-entry load use serde and
/// serde_json, and its remembered values convert to and from kui-types'
/// `Remembered` (`crates/kui-session/Cargo.toml`).
const SESSION_DIRECT: &[&str] = &["kui-persist", "kui-types", "serde", "serde_json"];

/// What the session's line finds in `graph`: each KUI crate but
/// kui-persist and kui-types, each GPU, window or objc2 crate, each async
/// runtime crate and `libc` that `kui-session` reaches.
fn session_offences(graph: &Graph) -> Vec<String> {
    reached(graph, "kui-session")
        .into_iter()
        .filter(|name| {
            (graph.members.contains_key(name) && name != "kui-persist" && name != "kui-types")
                || gpu_or_window(name)
                || RUNTIME_CRATES.contains(&name.as_str())
                || name == "libc"
        })
        .collect()
}

/// kui-session is a kui-persist store and pure placement logic: no window,
/// no runtime, no other KUI crate but kui-types' plain values. The controls: planted edges to the core,
/// a window crate, the runtime and libc are each found.
#[test]
fn kui_session_reaches_only_kui_persist_and_serde() {
    let graph = graph();
    let listed: BTreeSet<String> = SESSION_DIRECT.iter().map(|&n| n.to_owned()).collect();
    assert_eq!(
        direct(graph, "kui-session"),
        listed,
        "kui-session's normal dependencies changed: check the new one keeps it off every other \
         KUI, GPU, window, runtime and libc crate, then update SESSION_DIRECT"
    );
    let offences = session_offences(graph);
    assert!(offences.is_empty(), "kui-session reaches {offences:?}");
    for planted in ["kui-core", "winit", "tokio", "libc"] {
        assert!(
            session_offences(&with_edge(graph, "kui-session", planted))
                .contains(&planted.to_owned()),
            "a planted kui-session -> {planted} edge was not found"
        );
    }
}

/// Patterns forbidden in the public reference app and examples once `Unrooted`
/// and `SetupCx` construct the root body directly with its state handles and
/// theme look (R4 source gate).
const FORBIDDEN_SETUP_PATTERNS: &[&str] = &["body_mut", "set_look(", "Option<StateId"];

fn find_forbidden_setup_patterns(source: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        for &pat in FORBIDDEN_SETUP_PATTERNS {
            if line.contains(pat) {
                hits.push((idx + 1, pat));
            }
        }
    }
    hits
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read directory") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn reference_and_examples_avoid_post_mount_root_patching() {
    // Positive controls: the scanner catches each forbidden pattern.
    assert_eq!(
        find_forbidden_setup_patterns("lease.body_mut::<Root<App>>(root)"),
        vec![(1, "body_mut")]
    );
    assert_eq!(
        find_forbidden_setup_patterns("Root::<App>::set_look(&mut lease, themes.look())"),
        vec![(1, "set_look(")]
    );
    assert_eq!(
        find_forbidden_setup_patterns("handles: Option<StateId<Model>>"),
        vec![(1, "Option<StateId")]
    );

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dirs = [
        root.join("crates/kui-reference/src"),
        root.join("crates/kui-app/examples"),
        root.join("crates/kui-proofs/src"),
    ];
    let mut files = Vec::new();
    for dir in &dirs {
        collect_rs_files(dir, &mut files);
    }
    files.sort();
    assert!(
        files.len() >= 6,
        "expected >= 6 source files in reference + examples + proofs, found {}",
        files.len()
    );

    let mut offenders = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).expect("read source file");
        for (line, pat) in find_forbidden_setup_patterns(&src) {
            let rel = file.strip_prefix(&root).unwrap_or(file);
            offenders.push(format!("{}:{line}: forbidden `{pat}`", rel.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "reference app or examples still patch the root post-mount:\n{}",
        offenders.join("\n")
    );
}

/// Names the reference app (its source and its tests) never writes once
/// `kui::App` builds the window's options from the theme (F-422): the
/// options themselves, and the palette entry a hand-written clear colour was
/// converted through.
const FORBIDDEN_BOOTSTRAP_NAMES: &[&str] = &["WindowOptions", "PaletteEntry"];

fn find_forbidden_bootstrap_names(source: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        for &name in FORBIDDEN_BOOTSTRAP_NAMES {
            if line.contains(name) {
                hits.push((idx + 1, name));
            }
        }
    }
    hits
}

#[test]
fn the_reference_app_names_neither_window_options_nor_palette_entries() {
    // Positive controls: the scanner catches each name.
    assert_eq!(
        find_forbidden_bootstrap_names("let options = WindowOptions::default();"),
        vec![(1, "WindowOptions")]
    );
    assert_eq!(
        find_forbidden_bootstrap_names("\nPaletteEntry::from_color(DECK)"),
        vec![(2, "PaletteEntry")]
    );

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for dir in ["crates/kui-reference/src", "crates/kui-reference/tests"] {
        collect_rs_files(&root.join(dir), &mut files);
    }
    files.sort();
    assert!(
        files.len() >= 5,
        "expected >= 5 source files in kui-reference's src and tests, found {}",
        files.len()
    );

    let mut offenders = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).expect("read source file");
        for (line, name) in find_forbidden_bootstrap_names(&src) {
            let rel = file.strip_prefix(&root).unwrap_or(file);
            offenders.push(format!("{}:{line}: names `{name}`", rel.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "kui-reference builds its window by hand again (use `kui::App`):\n{}",
        offenders.join("\n")
    );
}

/// Case-insensitive named-look terms forbidden anywhere inside
/// `crates/kui-widgets/src/` once named looks live in their own `kui-theme-*`
/// crates (owner ruling 2026-11-25, R6, Batch 20 N1).
const FORBIDDEN_WIDGETS_LOOKS: &[&str] = &[
    "rubber",
    "smoked",
    "smk",
    "titanium",
    "trough",
    "ceramic",
    "machined_dark",
    "persimmon",
    "glacier",
    "plum",
    "cloud",
    "cyan",
];

/// Strip `kui-theme-<name>` / `kui_theme_<name>` crate references from doc
/// comments so docs can point users to external theme crates without bypassing
/// the look ban in code or other comments (Batch 20 N1 hole 5 / N4).
fn strip_theme_crate_names(doc_line: &str) -> String {
    let bytes = doc_line.as_bytes();
    let mut out = String::with_capacity(doc_line.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &doc_line[i..];
        let matched = rest.starts_with("kui-theme-") || rest.starts_with("kui_theme_");
        if matched {
            i += 10;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
            {
                i += 1;
            }
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn find_forbidden_widgets_looks(source: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        let cleaned;
        let scan = if trimmed.starts_with("///") || trimmed.starts_with("//!") {
            cleaned = strip_theme_crate_names(line);
            cleaned.as_str()
        } else {
            line
        };
        let lower = scan.to_ascii_lowercase();
        for &pat in FORBIDDEN_WIDGETS_LOOKS {
            if lower.contains(pat) {
                hits.push((idx + 1, pat));
            }
        }
    }
    hits
}

/// Colour literal constructors forbidden in `crates/kui-widgets/src/` outside
/// the probe theme's `crates/kui-widgets/src/probe/`, `crates/kui-widgets/src/ab.rs`,
/// doc comments, and `#[cfg(test)]` items (R6, Batch 20 N1 holes 1-3).
const FORBIDDEN_COLOR_LITERALS: &[&str] = &[
    "Srgb::hex(",
    "Srgb::rgba(",
    "Srgb::white(",
    "Srgb::black(",
    "Srgb {",
];

/// Structural check: public named theme items forbidden in `kui-widgets/src/`
/// outside the probe theme's `crates/kui-widgets/src/probe/` (Batch 20 N1 hole 5).
const FORBIDDEN_PUBLIC_THEME_TYPES: &[&str] = &[": Scheme", ": Palette", ": Feel", ": Theme"];

fn find_forbidden_color_literals(source: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    let mut pending_cfg_test = false;
    let mut skip_braces: usize = 0;

    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        if skip_braces > 0 {
            for b in trimmed.bytes() {
                if b == b'{' {
                    skip_braces += 1;
                } else if b == b'}' {
                    skip_braces -= 1;
                }
            }
            continue;
        }
        if trimmed == "#[cfg(test)]" || trimmed.starts_with("#[cfg(all(test,") {
            pending_cfg_test = true;
            continue;
        }
        if pending_cfg_test {
            if trimmed.is_empty() || trimmed.starts_with("#[") || trimmed.starts_with("//") {
                continue;
            }
            let opens = trimmed.bytes().filter(|&b| b == b'{').count();
            let closes = trimmed.bytes().filter(|&b| b == b'}').count();
            if opens > 0 {
                skip_braces = opens.saturating_sub(closes);
                pending_cfg_test = false;
                continue;
            }
            if trimmed.ends_with(';') || trimmed.ends_with(',') {
                pending_cfg_test = false;
            }
            continue;
        }
        if trimmed.starts_with("///") || trimmed.starts_with("//!") {
            continue;
        }
        let is_type_or_impl = trimmed.starts_with("pub struct Srgb")
            || trimmed.starts_with("struct Srgb")
            || trimmed.starts_with("impl Srgb");
        for &pat in FORBIDDEN_COLOR_LITERALS {
            if pat == "Srgb {" && is_type_or_impl {
                continue;
            }
            if trimmed.contains(pat) {
                hits.push((idx + 1, pat));
            }
        }
    }
    hits
}

fn find_forbidden_public_theme_items(source: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") {
            continue;
        }
        let is_const_or_static = (trimmed.starts_with("pub const ")
            && !trimmed.starts_with("pub const fn "))
            || trimmed.starts_with("pub static ");
        if is_const_or_static {
            for &ty in FORBIDDEN_PUBLIC_THEME_TYPES {
                if trimmed.contains(ty) {
                    hits.push((idx + 1, ty));
                }
            }
        }
    }
    hits
}

fn verify_testing_gated_mod(lib_src: &str, mod_decl: &str) -> bool {
    let lines: Vec<&str> = lib_src.lines().map(str::trim).collect();
    let Some(pos) = lines.iter().position(|&l| l == mod_decl) else {
        return false;
    };
    let mut i = pos;
    while i > 0 {
        i -= 1;
        let line = lines[i];
        if line == r#"#[cfg(any(test, feature = "testing"))]"# {
            return true;
        }
        if !line.starts_with("#[") && !line.starts_with("//") {
            return false;
        }
    }
    false
}

fn assert_look_gate_positive_controls() {
    assert_eq!(
        find_forbidden_widgets_looks("pub const DARK_TITANIUM: Scheme = ...;"),
        vec![(1, "titanium")]
    );
    assert_eq!(
        find_forbidden_widgets_looks("Finish::SmokedEmerald"),
        vec![(1, "smoked")]
    );
    assert_eq!(
        find_forbidden_widgets_looks("Token::SmkEmHi"),
        vec![(1, "smk")]
    );
    assert_eq!(
        find_forbidden_widgets_looks("// Soft Rubber comment"),
        vec![(1, "rubber")]
    );
    assert!(
        find_forbidden_widgets_looks("//! See `kui-theme-rubber` and `kui-theme-trough`.")
            .is_empty(),
        "doc comments may name external kui-theme-* crates"
    );
    assert_eq!(
        find_forbidden_widgets_looks("use kui_theme_rubber::THEME;"),
        vec![(1, "rubber")],
        "non-doc code still rejects kui_theme_rubber"
    );
    assert_eq!(
        find_forbidden_color_literals("let c = Srgb::hex(0xff_00_00);"),
        vec![(1, "Srgb::hex(")]
    );
    assert_eq!(
        find_forbidden_color_literals("let c = Srgb::rgba(255, 255, 255, 0.28);"),
        vec![(1, "Srgb::rgba(")]
    );
    assert_eq!(
        find_forbidden_color_literals("let c = Srgb::white(0.28);"),
        vec![(1, "Srgb::white(")]
    );
    assert_eq!(
        find_forbidden_color_literals("let c = Srgb::black(0.32);"),
        vec![(1, "Srgb::black(")]
    );
    assert_eq!(
        find_forbidden_color_literals("let c = Srgb { rgb: [0; 3], alpha: 1.0 };"),
        vec![(1, "Srgb {")]
    );
    assert_eq!(
        find_forbidden_color_literals(
            "struct Cache {\n    #[cfg(test)]\n    recomputes: u64,\n}\nfn paint() {\n    let _ = Srgb::rgba(255, 85, 26, 0.8);\n}\n"
        ),
        vec![(6, "Srgb::rgba(")],
        "a #[cfg(test)] struct field must not blind production code below it"
    );
    assert!(
        find_forbidden_color_literals(
            "#[cfg(test)]\nmod tests {\n    fn t() { let _ = Srgb::hex(0); }\n}\nfn after() {}\n"
        )
        .is_empty()
    );
    assert_eq!(
        find_forbidden_public_theme_items("pub const MY_LOOK: Scheme = ...;"),
        vec![(1, ": Scheme")]
    );
    assert!(verify_testing_gated_mod(
        "#[cfg(any(test, feature = \"testing\"))]\n#[doc(hidden)]\npub mod probe;",
        "pub mod probe;"
    ));
    assert!(!verify_testing_gated_mod(
        "#[doc(hidden)]\npub mod probe;",
        "pub mod probe;"
    ));
}

#[test]
fn kui_widgets_holds_no_named_rubber_look() {
    assert_look_gate_positive_controls();

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let widgets_src = root.join("crates/kui-widgets/src");
    let lib_src = std::fs::read_to_string(widgets_src.join("lib.rs")).expect("read lib.rs");
    assert!(
        verify_testing_gated_mod(&lib_src, "pub mod probe;"),
        "pub mod probe; in kui-widgets/src/lib.rs must stay gated by #[cfg(any(test, feature = \"testing\"))]"
    );
    assert!(
        verify_testing_gated_mod(&lib_src, "pub mod ab;"),
        "pub mod ab; in kui-widgets/src/lib.rs must stay gated by #[cfg(any(test, feature = \"testing\"))]"
    );

    let mut files = Vec::new();
    collect_rs_files(&widgets_src, &mut files);
    files.sort();
    assert!(
        files.len() >= 12,
        "expected >= 12 source files in crates/kui-widgets/src, found {}",
        files.len()
    );

    // The probe theme is a module directory: every file in it is exempt, and
    // `Path::starts_with` compares whole components, so a sibling such as
    // `probe_x.rs` is not.
    let probe_dir = Path::new("crates/kui-widgets/src/probe");
    let ab_rel = Path::new("crates/kui-widgets/src/ab.rs");
    let mut offenders = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).expect("read widgets source file");
        let rel = file.strip_prefix(&root).unwrap_or(file);
        let in_probe = rel.starts_with(probe_dir);
        for (line, pat) in find_forbidden_widgets_looks(&src) {
            offenders.push(format!("{}:{line}: forbidden look `{pat}`", rel.display()));
        }
        if !in_probe && rel != ab_rel {
            for (line, pat) in find_forbidden_color_literals(&src) {
                offenders.push(format!(
                    "{}:{line}: forbidden colour literal `{pat}`",
                    rel.display()
                ));
            }
        }
        if !in_probe {
            for (line, ty) in find_forbidden_public_theme_items(&src) {
                offenders.push(format!(
                    "{}:{line}: forbidden public theme item `{ty}`",
                    rel.display()
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "crates/kui-widgets/src/ must hold no named look, hardcoded colour literal, or public theme bundle:\n{}",
        offenders.join("\n")
    );
}

/// Scan non-comment, non-`#[cfg(test)]` Rust source lines for `patterns` (MT-D4 test 21).
fn find_clock_reads(source: &str, patterns: &[&'static str]) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    let mut pending_cfg_test = false;
    let mut skip_braces: usize = 0;

    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        if skip_braces > 0 {
            for b in trimmed.bytes() {
                if b == b'{' {
                    skip_braces += 1;
                } else if b == b'}' {
                    skip_braces -= 1;
                }
            }
            continue;
        }
        if trimmed == "#[cfg(test)]" || trimmed.starts_with("#[cfg(all(test,") {
            pending_cfg_test = true;
            continue;
        }
        if pending_cfg_test {
            if trimmed.is_empty() || trimmed.starts_with("#[") || trimmed.starts_with("//") {
                continue;
            }
            let opens = trimmed.bytes().filter(|&b| b == b'{').count();
            let closes = trimmed.bytes().filter(|&b| b == b'}').count();
            if opens > 0 {
                skip_braces = opens.saturating_sub(closes);
                pending_cfg_test = false;
                continue;
            }
            if trimmed.ends_with(';') || trimmed.ends_with(',') {
                pending_cfg_test = false;
            }
            continue;
        }
        if trimmed.starts_with("//") {
            continue;
        }
        // Strip inline `//` comments so doc/comment mentions never trigger.
        let code = trimmed.split("//").next().unwrap_or("");
        for &pat in patterns {
            if code.contains(pat) {
                hits.push((idx + 1, pat));
            }
        }
    }
    hits
}

/// MT-D4 §5.2 test 21: `kui-core` never reads the system wall clock
/// (`SystemTime`), and production `Instant::now` reads stay pinned to the
/// existing ingest budget and once-per-window epoch/base initializers.
#[test]
fn kui_core_reads_no_wall_clock_and_no_extra_instant_now() {
    // Positive controls for the scanner.
    assert_eq!(
        find_clock_reads(
            "let _ = SystemTime::now();",
            &["SystemTime", "Instant::now"]
        ),
        vec![(1, "SystemTime")]
    );
    assert_eq!(
        find_clock_reads("let _ = Instant::now();", &["SystemTime", "Instant::now"]),
        vec![(1, "Instant::now")]
    );
    assert!(
        find_clock_reads(
            "// SystemTime::now() and Instant::now() in comments\n#[cfg(test)]\nmod tests {\n    fn f() { let _ = (SystemTime::now(), Instant::now()); }\n}\n",
            &["SystemTime", "Instant::now"]
        )
        .is_empty()
    );

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let core_src = root.join("crates/kui-core/src");
    let mut files = Vec::new();
    collect_rs_files(&core_src, &mut files);
    files.sort();
    assert!(
        files.len() >= 20,
        "expected >= 20 source files in crates/kui-core/src, found {}",
        files.len()
    );

    // Exact allowlist of production `Instant::now` sites in kui-core:
    // - inbox.rs: ingest budget check
    // - anim.rs: once-per-window AnimTable epoch
    // - paint/mod.rs: once-per-window PaintTime base
    // - cells/row_table.rs: a bulk aside's time bound (`Shared::lock_bulk`,
    //   read only while a single-row write is counted in, 500 us an aside;
    //   the lane-D UI-lock council's ruling, 2026-12-10)
    // - phase/commands/undo.rs: the app undo hub's merge window, one read
    //   per push, a user action, not a frame (design 1.12 §3.3); every
    //   public push goes through `CommandBits::undo_push_now`
    let allowed_instant: &[(&str, usize)] = &[
        ("crates/kui-core/src/inbox.rs", 1),
        ("crates/kui-core/src/anim.rs", 1),
        ("crates/kui-core/src/paint/mod.rs", 1),
        ("crates/kui-core/src/cells/row_table.rs", 1),
        ("crates/kui-core/src/phase/commands/undo.rs", 1),
    ];

    let mut sys_hits = Vec::new();
    let mut instant_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for file in &files {
        let rel = file.strip_prefix(&root).unwrap_or(file);
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        // Skip dedicated test files (`*_tests.rs`, `tests.rs`) and `ab.rs` (timing harness).
        if rel_str.ends_with("_tests.rs")
            || rel_str.ends_with("/tests.rs")
            || rel_str == "crates/kui-core/src/ab.rs"
        {
            continue;
        }
        let src = std::fs::read_to_string(file).expect("read core source file");
        for (line, pat) in find_clock_reads(&src, &["SystemTime", "Instant::now"]) {
            if pat == "SystemTime" {
                sys_hits.push(format!("{rel_str}:{line}: forbidden `SystemTime`"));
            } else {
                *instant_counts.entry(rel_str.clone()).or_default() += 1;
            }
        }
    }
    assert!(
        sys_hits.is_empty(),
        "crates/kui-core/src must never read SystemTime:\n{}",
        sys_hits.join("\n")
    );
    let expected: std::collections::BTreeMap<String, usize> = allowed_instant
        .iter()
        .map(|&(path, count)| (path.to_owned(), count))
        .collect();
    assert_eq!(
        instant_counts, expected,
        "unexpected production Instant::now() calls in crates/kui-core/src"
    );
}
