# Third-party code and assets

KUI itself is licensed under MIT OR Apache-2.0 (see the root `LICENSE-*`
files). The following parts of this repository come from other projects and
keep their own licenses.

## Vendored crates

Both crates are copies of the packages published on crates.io, patched for KUI
and wired in through `[patch.crates-io]` in the root `Cargo.toml`. Each folder
has a `KUI-PATCH.md` that records the published archive's checksum, every
change KUI made, and the upstream issue or pull request for each change.

| Path | Upstream | Version | License |
|---|---|---|---|
| [`vendor/wgpu-core`](vendor/wgpu-core) | [gfx-rs/wgpu](https://github.com/gfx-rs/wgpu) | 31.0.1 | MIT OR Apache-2.0 ([`LICENSE.MIT`](vendor/wgpu-core/LICENSE.MIT), [`LICENSE.APACHE`](vendor/wgpu-core/LICENSE.APACHE)) |
| [`vendor/cosmic-text`](vendor/cosmic-text) | [pop-os/cosmic-text](https://github.com/pop-os/cosmic-text) | 0.19.0 | MIT OR Apache-2.0 ([`LICENSE-MIT`](vendor/cosmic-text/LICENSE-MIT), [`LICENSE-APACHE`](vendor/cosmic-text/LICENSE-APACHE)) |

## Fonts

Bundled in [`crates/kui-text/fonts`](crates/kui-text/fonts):

| Font | Files | License |
|---|---|---|
| IBM Plex Sans | `IBMPlexSans-Regular.ttf`, `IBMPlexSans-Italic.ttf` | SIL Open Font License 1.1 ([`IBMPlexSans-LICENSE.txt`](crates/kui-text/fonts/IBMPlexSans-LICENSE.txt)). Copyright © 2017 IBM Corp., Reserved Font Name "Plex". |
| Tuffy | `Tuffy.ttf` | Public domain ([`Tuffy-LICENSE.txt`](crates/kui-text/fonts/Tuffy-LICENSE.txt)). |

## Icons

The icon fonts in [`crates/kui-icons/fonts`](crates/kui-icons/fonts) are
subsets of Phosphor Icons' fonts in three weights, made by
`tools/icons/subset.sh` from the upstream release. kui-icons carries the
license text as `kui_icons::LICENSE`.

| Path | Upstream | Version | License |
|---|---|---|---|
| [`crates/kui-icons`](crates/kui-icons) (`fonts/*.ttf`) | [Phosphor Icons](https://phosphoricons.com) (npm package `@phosphor-icons/web`) | 2.1.2 | MIT ([`LICENSE-phosphor.txt`](crates/kui-icons/LICENSE-phosphor.txt)). Copyright © 2020-2021 Phosphor Icons. |

## Locale data

The locale fixtures in [`crates/kui-locale/testing`](crates/kui-locale/testing)
are test data, compiled in only under kui-locale's `testing` feature.

| Path | Upstream | License |
|---|---|---|
| [`crates/kui-locale/testing`](crates/kui-locale/testing) (`*.facts`) | [Unicode CLDR](https://cldr.unicode.org), as macOS 27.2 ships it | Unicode-3.0 ([`CLDR-LICENSE.txt`](crates/kui-locale/testing/CLDR-LICENSE.txt)). Copyright © 1991-2025 Unicode, Inc. |

## Dependencies from crates.io

Everything else is pulled from crates.io at build time, under its own license.
At the time of this snapshot, every dependency offers a permissive license:
MIT, Apache-2.0, BSD-2/3-Clause, ISC, Zlib, BSL-1.0, Unicode-3.0, Unlicense or
0BSD. Two of them also offer a copyleft alternative that KUI does not use:
`self_cell` (Apache-2.0 or GPL-2.0) and `r-efi` (MIT, Apache-2.0 or LGPL-2.1).
`cargo deny list` prints the full inventory. `cargo deny --locked --workspace
check -D advisory-not-detected advisories`, using [`deny.toml`](deny.toml),
gates security advisories.
