# Changelog

All notable changes to KUI are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and KUI uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Versions marked
alpha, beta or rc are pre-releases: their APIs may change between them.

## [Unreleased]

## [1.0.0-alpha.2] - 2026-12-18

Pre-release. APIs may change between alphas. Needs Rust 1.96 or later. Runs on macOS 14+ on Apple Silicon.

The second pre-release on the way to KUI 1.0: pop-ups, sheets and tooltips,
undo across the app, tables and long lists, full keyboard use, and numbers
and dates in the user's locale.

### Highlights

- Pop-ups: a view declares its floating panels (menus, lists, popovers) next to the rest of its content. They open beside the control they belong to, close on a press outside, a key or a lost focus, hand the focus back when they close, and play an enter and exit motion.
- More controls: sheets and alerts whose default button takes Enter, menu buttons with shortcuts and type-ahead in their menus, a spinner and a busy bar, skeleton rows, and `Notice` and `EmptyView` for messages and empty states.
- Tooltips: `ui.tip(text, style)` wraps any control, a disabled one too, and its text shows on a small card once the pointer rests there for half a second (at once when the pointer moves on from another tooltip), drawn in the window's look. A press, a key, the pointer leaving or the control moving (a scroll) closes it. A window on `AppRoot` hosts them.
- Requests: `Request` shows a remote value with one status line (updated at, reconnecting, offline, could not refresh, with Retry), or what stands in its place while there is none: a spinner or skeleton rows, the error with its reason and Retry, the offline and stopped blocks. A refresh that brings the same value lays nothing out, and Retry acts only on the request it started: a second press while that request is pending does nothing. kui-proofs' `controls_gallery` tours its states (`--tour request`).
- Undo for the whole app: a window keeps the app's edits and the focused text field's typing in one order, so Undo and Redo always take back the newest change, and the Edit menu follows along.
- Tables and long lists: a new `kui-table` crate (`kui::table` with the `table` feature) with fixed columns, a sticky header, row actions, keyboard moves and selection; `Table::on_sort` gets the new sort when a column's title is clicked, and `Table::resizable` lets a drag on a column's edge set its width. A list draws only the rows on screen, at any row count, and the optional `data` feature sorts, filters and totals large row sets off the UI thread, and a table shows the rows in that order.
- Keyboard: focus groups, Full Keyboard Access, a container's own Tab order, and scrolling with keys and presses in the scroll track; a window's main scroll takes the scroll keys while nothing has the focus.
- Numbers, amounts, dates and search in the user's locale (`kui-locale`): dates and times are written in the locale's own forms, typed numbers, amounts and dates parse back to values (`parse_number`, `parse_date`), search matches text the way macOS folds it, and a window follows the user's locale, today's date and time zone as they change.
- Icons: a `kui-icons` crate (a Phosphor Icons subset in three weights, one feature per weight, so a build links only the weights it names), the `Icon` widget and `paint_icon`, and `App::licences` for the app's notices. A feel picks the icon for each mark the controls draw (`GlyphRoles`); a theme written outside KUI names an icon for every `Glyph` role, so a later version that adds a role breaks it at compile time.
- Across launches, with kui-app's `session` feature: windows reopen where they were, and views remember small values (a split's fraction, a column's width, the selected tab, a list's position) under names the app chooses (`Lease::remember_slot`). Plus open and save panels as sheets.

### Breaking changes

- **records:** `Riders` (also `kui::records::Riders`) gains a public `base_dim` field: code that builds it as a struct literal adds the field, or ends with `..Default::default()`.
- **widgets:** `Scroll` gains three public fields, `scroll_keys`, `focusable` and `main`: code that builds it as a struct literal adds them. `Scroll::new` gives their defaults (the keys scroll it, it takes no focus, it is not the window's main scroll), and the methods of the same names set them.
- **frame:** `link_thread::LinkControl` gains a required method, `arm_frame_start(at, start)`. A link that wraps another forwards it to the inner link, so the window's `FrameStartHook` runs; a link with no hook to run may treat it as `arm_deadline` and drop the mark.
- **audio:** `kui_audio::testing` (`kui::audio::testing` through the facade), with its fake output, device and property source, now builds only with kui-audio's `testing` feature; through the facade, turn on `testing` together with `audio`.
- **locale:** `Fmt::code()` and `Fmt::symbol(on)` are gone: write `Fmt::currency_display(..)` with `CurrencyDisplay::Code`, `Symbol` or `Hidden`.
- **widgets, themes:** `kui_widgets::dashboard` is now `kui_widgets::panels`, and the themes' `DASHBOARD` look is `PANELS`. Its catalog id is `CatalogId::PANELS`: `CatalogId::DASHBOARD` still compiles but now names kui-dashboard's own catalog.
- **text:** `UnderlineCuts` is gone, and `Decorated::cuts` is now `Decorated::underline` (`UnderlinePieces`).
- **core:** `Phases::modal_opener` is removed.
- **session:** `SessionOptions` moved from kui-session to kui-app (`kui_app::SessionOptions`).

### Added

- **core:** `StateId::erased` and `ErasedStateId`: a state's id with its type forgotten, for a store that keeps states of many types. It is `Copy`, `Eq`, `Ord` and `Hash`, equal only to the id of the same state of the same window; a state put in a removed one's place gets a new id, so a kept id never names its successor. Its order is stable but unspecified.
- **core:** `Rd::revision`: a tracked read of a `Local` cell's edit count, to tell a value written again from the one read (compare two counts for equality only).
- **widgets:** `Click::HAS_ACTION`, false for `()`, so a `Request` without Retry shows no Retry key and owns no state for its press.
- **app:** The stores save when the app resigns active or hides
- **app:** Take the scroll bar's track-click setting as soon as it changes
- **app, host, persist:** App identity and the stores' exit flush
- **app, host, session:** The window's placement across runs
- **core:** The pure pop-up placement beside an anchor
- **core:** Owned state, made at a node's init and freed at its unmount
- **core:** App undo hub core
- **core:** Pop-up table, portals, placement and the anchor pass
- **core:** A Build's tracked read of the focused child
- **core:** Undo and Redo run the window's app undo hub
- **core:** A Paint can read the motion mode in effect
- **core:** A modal pop-up keeps Undo from the app behind it
- **core:** PaintCx::icon draws an icon on whole pixels
- **core:** A key's focus move scrolls the focus into view
- **core:** A hidden child its container puts to sleep runs nothing until it wakes
- **core:** A scope of controls with a member that is no control stops a debug build
- **core:** PaintCx::draw_line_round, a round-ended line that keeps its ends
- **core:** Hooks for tooltip and toast hosts: a pop-up's room, the last input, a call after the modals
- **core:** Tab steps on through a focus scope from a field in it
- **core:** Tell whether a local's last edit still waits in the marks
- **core:** Remember small view values per window across launches
- **core:** A node's init claims, reads and writes its remembered values
- **core:** A Build reads the last dispatch's clock and the window's covers
- **core, app:** The Edit menu follows the undo hub and the focus
- **core, tokio:** A retry keeps its failure, Reach, and start_or_fail
- **core, widgets:** Focus scopes, Full Keyboard Access and a container's own Tab order
- **core, widgets:** A focus scope of controls, which Tab passes whole with Full Keyboard Access off
- **data:** The data worker sorts, filters and totals off the UI thread
- **host:** Run-time menu titles and enabled state
- **host:** Command-period is Escape in the key translator
- **host:** Read each frame's GPU late start, with metrics
- **host:** The GPU pre-warm's encoder and one-buffer slot
- **host:** Wake the GPU just before each paced frame from the link thread
- **host:** One main-job timing table under `metrics`
- **host:** A paced frame's record carries the start its loop waited for
- **host:** Follow the scroll bar's track-click setting
- **host:** Feed Full Keyboard Access to the window
- **host:** Move the window and do the title-bar action on request
- **host:** A locale read takes Gregorian templates and checks itself against the OS
- **host, app:** File open and save panels as sheets
- **host, app:** A window's blur says when its own sheet took key
- **icons:** Add kui-icons, a Phosphor subset in three weights
- **icons:** Each weight's face is a feature, and a theme links only the weights it names
- **input:** A blur says where key went (BlurCause)
- **kui:** An app's icon sets and their licences
- **locale:** Numbers read back: parse_number, check_partial, keys, marks
- **locale:** Search folding from the OS's table, currencies through it
- **locale:** Dates and times in the user's locale
- **locale:** Each date and time form's fallback is reported and can be forced
- **locale:** A self-check names the styles and forms the OS writes otherwise
- **locale:** Dates read back from text: parse_date and detect_order
- **locale:** A window follows the OS's locale, today and time zone
- **locale:** A pin runs the app's locale handlers before the frame that shows it
- **overlay:** Pop-up dismissal gates and focus
- **overlay:** Pop-up exits, closing roots give up input, rect moves keep the side
- **overlay:** The core draws pop-up enters and exits on the placement row
- **pacing:** Plan unwarmed frames, mark frame starts, add the pre-warm switch
- **pacing:** Gate the GPU pre-warm on its repeats; sum a repeated frame's moves
- **pacing:** Trip the GPU pre-warm on share; set_prewarm takes the instant
- **pacing:** Count the pre-warm's share over the frames planned with it on
- **pacing:** The GPU pre-warm is off by default
- **pacing:** Say what each reading was read with, under a metrics feature
- **pacing:** A reading says what a lowering would give back
- **paint:** Stroke_line, with a Stroke's caps, built-in dashes and snap
- **persist, session, host:** Identity on the executor, set-aside in one open
- **proofs:** A gallery window for the everyday controls
- **render:** A modal's dim in the composite and the band under it
- **table:** Add kui-table crate, fixed columns, sticky head, and ScrollAt
- **table:** Add row actions, hover node, priority tiers, anchors, and alerts
- **table:** Add Cursor nav verbs, focused keys, reveal, and SelectionBody
- **table:** A key-addressed slot pool on the list's window
- **table:** Show rows that a data worker orders
- **table:** Sort by a column's title and resize a column by its edge
- **text:** Numeric underlines skip ink
- **text:** Icon sets in the font library
- **text:** Icon weights by device size, prewarmed as drawn
- **text, core:** Pinned shapes a full cache never drops
- **widgets:** Add ScrollState reads, set_offset_in, and pending reveal_y
- **widgets:** The generic set and the feel's pop-up metrics
- **widgets:** A pop-up motion type of its own
- **widgets:** The scroll model seam and the thumb drag
- **widgets:** Pop-ups a view declares while their state is open
- **widgets:** A pop-up with no id is keyed by the container it is in
- **widgets:** A virtual list of fixed-pitch rows at any count
- **widgets:** Text fields pass Undo on unless the typing is newest
- **widgets:** A list keeps the row the key focus is in
- **widgets:** Keys and track presses scroll
- **widgets:** The spinner and the busy bar
- **widgets:** Enter in a sheet's field presses its default button
- **widgets:** The Icon widget, paint_icon and a feel's glyph roles
- **widgets:** The Selector glyph role, a pop-up's up and down marks
- **widgets:** A scroll bar's track press follows the system setting
- **widgets:** Skeleton, Notice, EmptyView and GlyphKey
- **widgets:** Notice::bare, a notice's content for a card's own face
- **widgets:** A window's main scroll takes the keys while nothing has the focus
- **widgets:** Menu buttons, with shortcuts and type-ahead in their menus
- **widgets:** An icon whose set lacks the weight asked for draws in the nearest it has
- **widgets:** Request shows a request's value, or its loading, failure and offline states
- **widgets, core:** Sheets and alerts, whose default button takes Enter
- **widgets, core:** Menu lists, highlighted by the pointer or the keys
- **widgets, themes:** Popover, the card a pop-up's content sits on, and PopupState::closer
- **widgets, themes, core:** Tooltips that show once the pointer rests on a control

### Changed

- **core:** A node that unmounts while the pointer is over it now hears `Event::Leave`, so what it set on Enter can be undone. It hears it with no size, and what it requests then (a capture, the focus) is dropped. `NodeFlags::HOVERED` marks the nodes on the hover chain.

### Performance

- **render:** A pressed key patches the painter list's cut in place instead of cutting the whole list again
- **cells:** A Latest's readers never wait for a writer stopped mid-store
- **core:** Give the row table's lock an owner the kernel can push
- **core:** Send a row table's wake with its first shown write
- **core:** Stand a bulk write aside for one single-row hand-off
- **core:** Bound a bulk aside for single writes in yields and in time
- **core:** A window reserves room for 512 marks when it is made
- **core:** Carry a numeric figure's right edge from its placement
- **core:** Boxes are used again when nodes mount
- **core:** A key tests the shortcut node's sleep without looking the node up
- **input:** A dispatch's pop-up check is inline again
- **locale:** A currency token as written first, then folded
- **locale:** No fold where ASCII meets a fold that never starts with it; Latin marks under Arabic ones
- **locale:** A search over ASCII text skips to where a match may start, eight bytes a word
- **locale:** Money in another currency than the locale's finds its entry faster
- **pacing:** A present deadline's solve finds the after-idle edge once
- **pacing:** Rarely-run code out of the steady reading's inline path
- **pacing:** The reading out of line from the window loop's iteration
- **pacing:** Set the repeat's mark in the cold path
- **persist:** A nudge with nothing pending returns at once
- **persist:** A store's touch takes no lock
- **render:** Carry each child group's entry across a cut, and vacate what a cut leaves
- **render:** A full pass shares one query across child groups in a row
- **render:** A cut keeps whole the groups that did not change
- **render:** The cut's loop split from the whole-layering one
- **render:** A group's bounds tree follows the group across cuts
- **render:** Only child groups' stretches keep the in-stretch union
- **render:** Build the draw lists only on frames drawn whole
- **render:** Splice the painter list when a segment's run count changes
- **render:** Walk the painter list past an eighth of it changed
- **render:** Build waiting exact lists with room when an address change asks for it
- **render:** A cut rebases the absolute layers from the groups it changed
- **table:** Skip a second slot lookup when a reveal moves no rows
- **table:** Paint the selection from the row position it holds
- **table:** A cursor move on a fed table follows only the watched slot
- **table, widgets:** An arrow key's grid checks cost one compare each
- **text:** One scaler for a numeric table's outline warm-up
- **text:** Measure a first paint's misses through a scaler a run
- **text:** A glyph keeps its key and whole-pixel place from shape time
- **text, core:** One shape check, one style read and kept pieces for a decorated repaint
- **vendor:** Shape a left-to-right line without the bidi algorithm
- **widgets:** A virtual list reads its pitch and its end once a move

### Fixed

- **host:** Log why a window drag is refused
- **app:** A window in full screen is saved as full screen from its start
- **app:** A window quit in full screen comes back where it was
- **app:** A capture tells a display that took another's frame apart
- **app:** The exit removes a launch marker a failed save puts back
- **app:** A clean exit removes its launch marker even when a save is still removing it
- **bundle:** Language subtags need two to eight characters
- **bundle:** A stopped run no longer runs out the wait for which app opens a link
- **core:** The covered epoch moves at the show too; pin the deadlines' order and per-input bound
- **core:** Wake the row table's worker when a row's == panics mid-page
- **core:** End a numeric figure's lines at its glyphs' right edge
- **core:** A sheet's typing spares the app's redo list
- **core:** A tooltip host can trust hover_by_move after a capture ends
- **core:** The session stamps its run on remembered values, and a window restored nothing makes no table
- **core, widgets:** A sheet's cancel holds its confirm until the next frame
- **host:** Reading a locale no longer ends the process on macOS 14
- **host:** The sheet-key trace cannot panic, and writes past the table's borrow
- **host:** A cancelled sheet's loss of key goes before the end
- **host:** An empty Undo or Redo name shows the declared title
- **host:** The template locale keeps the clock, and a locale read formats only what it checks
- **host, app:** A sheet that ends with key elsewhere sends its window's blur
- **inbox:** Unfair lock for the queue, parked blocking producers
- **latest-map:** Unfair lock, paged set_all, writers stand aside for the UI end
- **link:** Every link must forward a paced frame start's mark
- **locale:** Fallbacks, builder signs and marks, one currency display
- **locale:** A date form too long for its words is replaced once per locale, and reported
- **locale:** Raw facts too large for a locale give the ASCII one, not empty signs
- **locale:** Raw facts past the text limit report other marks as fallen back
- **locale:** The clocks fall back together, and the numbers are checked beside a money mark fallback
- **overlay:** A kept pop-up stays above the pop-up it is in
- **overlay:** Pop-up motions end on their exact row, and a cover owes it
- **overlay:** A cover clears owed end rows; nothing drawn is opacity shown as 0
- **pacing:** A path left mid-drain keeps a lowest the ladder set
- **pacing:** A lowest floor the ladder set is rechecked once
- **pacing:** Lead a recheck's frames deep
- **pacing:** An inconclusive recheck doubles the wait for the next
- **pacing:** Judge a recheck's frame as a rise check's frame
- **pacing:** A recheck is done after two unchanged readings in a row
- **pacing:** A late wake takes back the plan a path change moved back
- **pacing:** Seed the glass offset at a display or rate change
- **pacing:** A frame after idle is a rest for the floor, never below the lowest
- **pacing:** A lone run lowers the floor only at five readings over 3.5 s
- **pacing:** Count the idle gap in rounded whole refreshes, as the grid does
- **pacing:** A lone frame held at the lowest opens the guard's run
- **pacing:** A lowest read lower stays provisional until confirmed
- **pacing:** A lowered floor keeps the reserve's reference while thin
- **pacing:** A lowest brought back rechecks the level below once
- **pacing:** A lowering a path change cuts off is rechecked on the way back
- **pacing:** A lowering cut off mid-drain keeps no lowest for its path
- **persist:** Drop closed stores' entries when a store registers
- **persist:** A store that gives its change up lists the loss before it leaves the unsaved count
- **render:** First uses since a cut stay ahead past one chunk
- **render, text:** A hostile colour face cannot hold the raster worker
- **session:** The Dock no longer moves a restored window
- **session:** A narrower window keeps its own title bar reachable
- **session:** A restored window opens inside its display's visible frame
- **table:** Check the header's text against the header's own height
- **table:** Name the table's parts by part handles
- **table:** Let a press on a keyed table take the focus
- **table:** The table's end on the port's grid; a reveal before the first frame follows its key
- **text:** Count a face's failed colour decodes apart from its slow ones
- **text:** Hold numeric extents by size too, reserved at prewarm
- **text:** Reserve a numeric underline's band extents at prewarm
- **text:** Scale an underlined numeric table's outlines when it lands
- **text:** Scale a numeric table's outlines once per table, at every way in
- **text:** Give a colour box's image back once measured
- **text, app:** The raster thread's host times colour decodes, so the engine reads no clock
- **widgets:** Sync the scroll port's at-start flags after a reveal
- **widgets:** An equal set_offset cancels a pending reveal; a reveal's end on the port's grid
- **widgets:** Pop-ups keyed per declaration, held keys and late dismissals
- **widgets:** A wait figure asks for a frame only when it changes
- **widgets:** A pop-up closed earlier in the same input runs no Enter action
- **widgets:** Retry never takes a request of a state put in a removed one's place for its press
- **widgets:** Retry takes for its press only the request the press started
- **widgets:** A tip whose delay passes the clock's end leaves no wait armed
- **widgets, core:** A menu opened with Control held keeps its arrows and Enter
- **widgets, core:** A menu list shared by two windows is measured in each
- **widgets, core:** Enter no longer confirms a sheet that closed earlier in the same input

Plus 344 internal changes (tests, docs, tooling). Full comparison: [v1.0.0-alpha.1...v1.0.0-alpha.2](https://github.com/aegonz/kui-rs/compare/v1.0.0-alpha.1...v1.0.0-alpha.2).

## [1.0.0-alpha.1] - 2026-12-11

Pre-release. APIs may change between alphas. Needs Rust 1.96 or later. Runs on macOS 14+ on Apple Silicon.

The first pre-release on the way to KUI 1.0. It replaces the 0.32 core with a
rewritten one, so almost every API has changed since 0.32.1, and APIs will keep
changing between pre-releases. macOS 14+ on Apple Silicon only.

### Highlights

- A new core: state lives in typed cells, and a write marks only the nodes that read it, so the work in a frame follows what changed instead of re-running or diffing the whole view.
- Frames on time: each window paces its frames from its display's own refresh (120 Hz, 165 Hz or whatever the panel runs), presents late in the refresh, and always waits for vsync. An idle window builds no frames at all.
- A new renderer: draw records go straight into GPU buffers that stay mapped, only damaged areas are redrawn, and hovering, scrolling, typing and resizing allocate nothing once warm.
- One crate to import, `kui`, with a prelude and a reference app built on it alone. Widgets include text fields, number fields, lists, menus and a snap-grid dashboard; looks ship as separate theme crates, two of them included.
- Pieces for real apps: numbers formatted in the user's locale, app state saved in the background without ever leaving a broken file, async work beside the UI through tokio, short sound cues, and packaging as a signed macOS app for development.

### Breaking changes

- The 0.32 API is gone. There is no upgrade path from 0.32.1: start from the reference app.

2446 commits since 0.32.1. Full comparison: [v0.32.1...v1.0.0-alpha.1](https://github.com/aegonz/kui-rs/compare/v0.32.1...v1.0.0-alpha.1).

## [0.32.1] - 2026-09-24

The v1 baseline, scrubbed for publication. Earlier history is private.

[Unreleased]: https://github.com/aegonz/kui-rs/compare/v1.0.0-alpha.2...main
[1.0.0-alpha.2]: https://github.com/aegonz/kui-rs/compare/v1.0.0-alpha.1...v1.0.0-alpha.2
[1.0.0-alpha.1]: https://github.com/aegonz/kui-rs/compare/v0.32.1...v1.0.0-alpha.1
[0.32.1]: https://github.com/aegonz/kui-rs/tree/v0.32.1
