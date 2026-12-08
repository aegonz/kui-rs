# kui-bundle: the dev bundle tool

Builds a KUI program through cargo and packages it as an ad hoc signed macOS
`.app`, for development and tests (roadmap 1.11b; it extends F-559). URL
schemes, notifications and the Keychain need a bundle id to be tested at all;
this tool gives a program one.

```sh
cargo kui-bundle -p kui-reference                 # the package's binary
cargo kui-bundle -p kui-reference --example dashboard --release
cargo kui-bundle --bin my-app --launch -- --flag  # bundle, then the proof launch
```

The bundle is written to `<target-dir>/<profile>/bundle/<Name>.app` (`debug`
for the dev profile) and its path is the last line on stdout. Each run builds
it from nothing, signs it, and checks it with `codesign --verify --strict` and
`plutil -lint`; either check failing fails the run. `--help` lists the flags.

An app outside KUI's workspace runs the tool through its manifest, or
installs it:

```sh
cargo run --manifest-path ../kui/crates/kui-bundle/Cargo.toml -- --manifest-path Cargo.toml
cargo install --path ../kui/crates/kui-bundle && kui-bundle --manifest-path Cargo.toml
```

## The bundle facts

An app declares them in its crate's `Cargo.toml`:

```toml
[package.metadata.kui.bundle]
id = "com.example.ledger"                   # required: CFBundleIdentifier
name = "Ledger"                             # default: the target's name
icon = "assets/icon.png"                    # a .png (converted) or .icns (copied)
build = "42"                                # CFBundleVersion; default: the version
category = "public.app-category.finance"    # LSApplicationCategoryType
url_schemes = ["ledger"]                    # CFBundleURLTypes
document_types = [
    { name = "CSV file", content_types = ["public.comma-separated-values-text"], role = "Editor" },
]

[package.metadata.kui.bundle.examples.oauth_probe]
url_schemes = ["ledger-probe"]              # an example's own keys
```

- **`id`**: letters, digits and `-`, in parts joined by `.`.
- **`name`**: CFBundleName, CFBundleDisplayName and the `.app` folder's name;
  not blank, no `/` or `:`, not starting with `.`, no space at either end.
- **`icon`**: relative to the `Cargo.toml`. A `.png` (1024 by 1024 is best)
  becomes `AppIcon.icns` through the system's `sips` and `iconutil`. Without
  one the bundle has no icon.
- **The version** is always the package's (CFBundleShortVersionString).
- **`url_schemes`**: lowercase, RFC 3986 scheme syntax. `http`, `https`, `file`
  and `mailto` are refused: a dev bundle registered for them would take the
  browser's, Finder's or Mail's links.
- **`document_types`**: `name` and `content_types` (uniform type identifiers)
  are required. `role` is `Editor`, `Viewer` (the default), `Shell` or `None`.
  `rank` is `Owner`, `Default`, `Alternate` (the default) or `None`: with
  `Alternate` a dev bundle never becomes the default app for a file type.
- **Examples**: an example bundles with the id `<id>.<example>` (`_` becomes
  `-`) and the example's name. It keeps the package's `icon`, `build` and
  `category`, and claims none of its URL schemes or document types (it would
  take the app's links). Its own table,
  `[package.metadata.kui.bundle.examples.<name>]`, may set any key but
  `examples`.

An unknown key, a value of the wrong type or a value that breaks a rule stops
the tool before it builds, with a message naming the package, the table, the
key and the rule.

## The Info.plist

Written by the tool's own XML writer in `plutil`'s exact form (keys sorted,
`&`, `<` and `>` escaped). Every bundle carries:

| Key | Value |
|---|---|
| `CFBundleDevelopmentRegion` | `en` |
| `CFBundleExecutable` | the target's name |
| `CFBundleIdentifier`, `CFBundleName`, `CFBundleDisplayName` | from the facts |
| `CFBundleInfoDictionaryVersion` | `6.0` |
| `CFBundlePackageType` | `APPL` (and `Contents/PkgInfo` = `APPL????`) |
| `CFBundleShortVersionString`, `CFBundleVersion` | the version, the build |
| `LSMinimumSystemVersion` | `14.0`: KUI's floor, the workspace's `MACOSX_DEPLOYMENT_TARGET` (a test holds them equal) |
| `NSHighResolutionCapable` | true |
| `NSPrincipalClass` | `NSApplication` |
| `NSSupportsAutomaticTermination`, `NSSupportsSuddenTermination` | false (the macOS defaults, written down: the OS never ends the app silently, so its exit hook runs on every quit) |

and, when the facts give them, `CFBundleIconFile`, `LSApplicationCategoryType`,
`CFBundleURLTypes` and `CFBundleDocumentTypes`.

## The proof launch (`--launch`, F-559)

After the bundle is checked, `--launch` runs it the way a user's app runs:

- `open -n -W` through LaunchServices, with no role pin (no `taskpolicy`, no
  `at-owner-priority`): the app runs at the role LaunchServices gives it.
- A separate `caffeinate -d` keeps the display awake, so the app never needs
  to.
- `pmset -g assertions` is read when the app's pid appears, then every 5 s
  while it runs (`--launch-every <s>`; 0 reads once). Every reading is judged:
  no assertion owned by, or made for, the app's pid. The control: caffeinate's
  own `PreventUserIdleDisplaySleep` must be in each reading. caffeinate
  watches the tool's pid (`-w`), so it ends with the tool even when the tool
  is killed.
- `<Name>.launch.txt` beside the bundle holds a line per reading, the verdict,
  and the first, the last and any failing reading whole.

The app's output goes to `<Name>.stdout.txt` and `<Name>.stderr.txt`; the
three files are removed before each launch. A failing verdict, an app gone
before a reading saw it running, or a failed `open` fails the run.

## Signing recipe

**Now: development, ad hoc.** `codesign --force --sign -` signs with no
identity. The bundle runs on the machine that built it; Gatekeeper refuses it
elsewhere. An ad hoc signature changes on every build, so the Keychain asks
again for each rebuild's access to an item. To keep Keychain grants across
rebuilds, sign with an Apple Development identity:

```sh
security find-identity -v -p codesigning           # the identities you have
cargo kui-bundle -p my-app --sign "Apple Development: <name> (<team>)"
```

**Later, in KUI (roadmap 2.15):** the hardened runtime and an entitlements
template join the same signing step, as `codesign --options runtime
--entitlements <file>`. The tool signs the bundle once, after the layout, so
those flags are the only change.

**Always app-side (ruling 4, 2026-12-07):** release signing, notarization and
updates. KUI ships no release pipeline. An app that starts from this tool's
`.app` re-signs it first; the ad hoc bundle is never submitted as it is:
`codesign --force --options runtime --timestamp --entitlements <file> --sign
"Developer ID Application: <name> (<team>)" <app>`, then a zip of it to
`xcrun notarytool submit <app>.zip --wait`, then `xcrun stapler staple
<app>`.
