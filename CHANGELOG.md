# Changelog

All notable changes to KUI are listed here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and KUI uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Versions marked
alpha, beta or rc are pre-releases: their APIs may change between them.

## [Unreleased]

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

[Unreleased]: https://github.com/aegonz/kui-rs/compare/v1.0.0-alpha.1...main
[1.0.0-alpha.1]: https://github.com/aegonz/kui-rs/compare/v0.32.1...v1.0.0-alpha.1
[0.32.1]: https://github.com/aegonz/kui-rs/tree/v0.32.1
