# kui-bundle: the dev bundle tool

Builds a KUI program through cargo and packages it as an ad hoc signed macOS
`.app`, for development and tests (roadmap 1.11b; it extends F-559). URL
schemes, notifications and the Keychain need a bundle id to be tested at all;
this tool gives a program one.

```sh
cargo kui-bundle -p kui-reference                 # the package's binary
cargo kui-bundle -p kui-reference --example dashboard --release
cargo kui-bundle --bin my-app --open --stderr err.txt -- --flag  # bundle, then launch as a user would
cargo kui-bundle --bin my-app --run -- --flag     # bundle, then run it in this terminal
cargo kui-bundle --bin my-app --launch            # bundle, then F-559's proof launch
cargo kui-bundle --bin my-app --check             # print the Info.plist, build nothing
```

The bundle is written to `<target-dir>/<profile>/bundle/<Name>.app` (`debug`
for the dev profile) and its path is the first line on stdout, printed once
the bundle is checked and before any launch. Each run builds it from nothing,
signs it, and checks it with `codesign --verify --strict` and `plutil -lint`;
either check failing fails the run. Then it registers the bundle with
LaunchServices (`lsregister -f`), so its URL schemes and document types work at
once: a link to a scheme of a bundle LaunchServices has never seen fails with
-10814. Stderr names the signature's code hash (`kui-bundle: CDHash <hex>`, read
with `codesign -d`; of the native slice, for a universal binary): the same bytes
sign to the same hash, so equal hashes say two runs made the same code.
`--check` builds nothing: it prints the Info.plist the metadata resolves to
(with KUI's floor as the minimum: a build writes its binary's own, and refuses
one built below the floor; set `MACOSX_DEPLOYMENT_TARGET`), so a manifest's
table is checked in milliseconds. `--help` lists the flags.

**Not in a temporary folder** (F-680): macOS binds no URL scheme to an app in
`/tmp`, `/var/folders` or `$TMPDIR`, even registered (`lsregister -dump` lists
the scheme, and every link still fails with -10814). Build an app whose links
you test elsewhere (`CARGO_TARGET_DIR`); the tool warns when the bundle is in
one.

**One copy per scheme.** Every bundle the tool makes is registered, so each
checkout or build profile that bundles the same app adds a copy that claims
the same schemes, and LaunchServices picks one of them for a link. After
registering, the tool asks LaunchServices which app a link with each of the
bundle's schemes opens and says so on stderr: `kui-bundle: <scheme>: links
open this bundle`, or a warning that names the other copy, or that no app
opens them (a bundle in a temporary folder). It waits up to 5 s for that
answer, counted by its own polls: a stopped run (such as Ctrl-Z or a
test fence) counts as one poll. To test links against one build,
name it (`open -a <bundle> '<scheme>://...'`), and take the others out with
`lsregister -u <other .app>` (`lsregister` is in
`/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/`);
a link an app opens itself goes wherever LaunchServices picks.

Inside KUI's workspace `cargo kui-bundle` is an alias for
`cargo run --locked -p kui-bundle --` (`.cargo/config.toml`), so it always runs
the checkout's own tool. That config also forces `MACOSX_DEPLOYMENT_TARGET` to
KUI's floor, and the tool's build inherits it: an outside app bundled through
the alias (`--manifest-path`) builds at 14.0 whatever its own config says, so
run the tool from the app's own repository to use its target. Anywhere else,
install the binary once; it is named `cargo-kui-bundle`, so cargo runs it as its
`kui-bundle` subcommand:

```sh
cargo install --path ../kui/crates/kui-bundle    # then, in the app's repository:
cargo kui-bundle -p my-app
cargo run --manifest-path ../kui/crates/kui-bundle/Cargo.toml -- --manifest-path Cargo.toml  # without installing
```

With the binary installed, `cargo kui-bundle` inside KUI's workspace still
runs the alias, and cargo warns that the alias shadows the installed
subcommand (cargo issue 10049, which plans to make that an error). Either
ignore the warning there, or uninstall (`cargo uninstall kui-bundle`) on a
machine that works inside KUI.

## The bundle facts

An app declares them in its crate's `Cargo.toml`:

```toml
[package.metadata.kui.bundle]
id = "com.example.ledger"                   # required: CFBundleIdentifier
name = "Ledger"                             # default: the target's name
icon = "assets/icon.png"                    # a .png (converted) or .icns (copied)
build = "42"                                # CFBundleVersion; default: derived from the version
category = "public.app-category.productivity"  # LSApplicationCategoryType
development_region = "en"                   # CFBundleDevelopmentRegion; default: en
url_schemes = ["ledger"]                    # CFBundleURLTypes
document_types = [
    { name = "CSV file", content_types = ["public.comma-separated-values-text"], role = "Editor" },
]
local_network_usage = "Ledger reads prices from a server on your network."  # NSLocalNetworkUsageDescription

[package.metadata.kui.bundle.plist]         # any other Info.plist key, as written
NSAppleEventsUsageDescription = "Ledger scripts Numbers."
LSRequiresNativeExecution = true
LSArchitecturePriority = ["arm64"]

[package.metadata.kui.bundle.examples.oauth_probe]
url_schemes = ["ledger-probe"]              # an example's own keys
```

- **`id`**: letters, digits and `-`, in parts joined by `.`.
- **`name`**: CFBundleName, CFBundleDisplayName and the `.app` folder's name;
  not blank, no `/` or `:`, not starting with `.`, no space at either end.
- **`icon`**: relative to the `Cargo.toml`. A `.png` (1024 by 1024 is best)
  becomes `AppIcon.icns` through the system's `sips` and `iconutil`. Without
  one the bundle has no icon.
- **The version** is always the package's, as `major.minor.patch`
  (CFBundleShortVersionString): Apple reads it as up to three integers, so a
  pre-release (`-alpha.1`) and build metadata (`+abc`) are left out.
- **`build`**: CFBundleVersion, one to three integers joined by `.` (`42`,
  `1.0.10001`). Without it the tool derives one from the package's version
  that sorts as SemVer does, so a later pre-release always gets a greater
  build: `major.minor.T`, where `T` reads as the patch, a stage digit (1
  `alpha`, 2 `beta`, 3 `rc`, 9 a release), then the pre-release's number in
  four digits.

  | Version | CFBundleShortVersionString | CFBundleVersion |
  |---|---|---|
  | `1.0.0-alpha.1` | `1.0.0` | `1.0.10001` |
  | `1.0.0-beta.2` | `1.0.0` | `1.0.20002` |
  | `1.0.0-rc.10` | `1.0.0` | `1.0.30010` |
  | `1.0.0` | `1.0.0` | `1.0.90000` |
  | `0.32.1` | `0.32.1` | `0.32.190000` |

  Plain `major.minor.patch` would give 1.0.0 and all its pre-releases one
  build, so LaunchServices and an updater could not tell them apart; and
  three integers leave no room below `1.0.0` for its pre-releases, so a
  release takes the highest stage digit. Another pre-release (`-dev`,
  `-alpha` with no number), a number over 9999, or a patch over 21473 has
  no derived build: the tool stops and asks for `build`.
- **`development_region`**: the language the app's own words are in, a
  language ID (`en`, `de`, `pt-BR`, `zh-Hans`); `en` when not set. macOS gives
  an app the user's region with a language the app has, so a German user of
  an English app gets `en_DE`: English words with German separators, date
  order and currency, as a native app shows them. The region is always the
  user's (a `pt-BR` app gives a German user `pt_DE`). The tool declares this
  one language; an app in more lists them all in `CFBundleLocalizations`
  through the `plist` table, and then a German user gets `de_DE` and a French
  one the development language, `en_FR`. A program run without a bundle
  (`cargo run`) declares no language and gets the user's own (`de_DE`): its
  numbers usually look the same, but month and day names are in the user's
  language, so bundle it to see what a user sees.
- **`url_schemes`**: lowercase, RFC 3986 scheme syntax. `http`, `https`, `file`
  and `mailto` are refused: a dev bundle registered for them would take the
  browser's, Finder's or Mail's links.
- **`document_types`**: `name` and `content_types` (uniform type identifiers)
  are required. `role` is `Editor`, `Viewer` (the default), `Shell` or `None`.
  `rank` is `Owner`, `Default`, `Alternate` (the default) or `None`: with
  `Alternate` a dev bundle never becomes the default app for a file type.
- **`local_network_usage`**: the text of macOS's Local Network prompt, for an
  app that talks to a host on the LAN (not blank). Without it macOS shows its
  own text.
- **`plist`**: a table of other Info.plist keys, written as given: a string, a
  boolean, an integer or an array of strings (no nested tables, no
  fractions). A key is printable ASCII. A key the template writes (the table
  below, `NSLocalNetworkUsageDescription` included) is refused by name, with
  the metadata key that sets it: `CFBundleURLTypes` comes from `url_schemes`,
  where the scheme rules apply, never from a pass-through value.
- **Examples**: an example bundles with the id `<id>.<example>` (`_` becomes
  `-`) and the example's name. It keeps the package's `icon`, `build`,
  `category`, `development_region`, `local_network_usage` and `plist`, and
  claims none of its URL schemes or document types (it would take the app's
  links). Its own table, `[package.metadata.kui.bundle.examples.<name>]`, may
  set any key but `examples`; a key it sets replaces the package's whole (its
  own `plist` table is the example's only pass-through keys, and `plist = {}`
  drops the package's). An example cannot drop an inherited
  `local_network_usage`: a blank text is refused.

An unknown key, a value of the wrong type or a value that breaks a rule stops
the tool before it builds, with a message naming the package, the table, the
key and the rule.

## The Info.plist

Written by the tool's own XML writer in `plutil`'s exact form (keys sorted,
`&`, `<` and `>` escaped). Every bundle carries:

| Key | Value |
|---|---|
| `CFBundleDevelopmentRegion` | `development_region`: `en` unless the app names its own language |
| `CFBundleExecutable` | the target's name |
| `CFBundleIdentifier`, `CFBundleName`, `CFBundleDisplayName` | from the facts |
| `CFBundleInfoDictionaryVersion` | `6.0` |
| `CFBundlePackageType` | `APPL` (and `Contents/PkgInfo` = `APPL????`) |
| `CFBundleShortVersionString`, `CFBundleVersion` | the version as `major.minor.patch`; the build, set or derived (above) |
| `LSMinimumSystemVersion` | the binary's own minimum, its `minos` (`LC_BUILD_VERSION`, which the linker writes from `MACOSX_DEPLOYMENT_TARGET`), so the plist never admits a macOS the loader refuses. Below KUI's floor, `14.0`, the tool refuses the binary and names the fix. KUI's workspace builds at the floor (`.cargo/config.toml`; a test holds the two equal); an app outside it may build higher, and its bundle says so, when the tool runs from the app's own repository (through KUI's alias the build inherits KUI's forced 14.0) |
| `NSHighResolutionCapable` | true |
| `NSPrincipalClass` | `NSApplication` |
| `NSSupportsAutomaticTermination`, `NSSupportsSuddenTermination` | false (the macOS defaults, written down: the OS never ends the app silently, so its exit hook runs on every quit) |

and, when the facts give them, `CFBundleIconFile`, `LSApplicationCategoryType`,
`NSLocalNetworkUsageDescription`, `CFBundleURLTypes` and
`CFBundleDocumentTypes`; then the `plist` table's keys.

## Launching

After the bundle is checked, the tool can launch it three ways. Arguments
after `--` go to the app; `--env NAME=VALUE` (repeatable) sets a variable for
it.

- **`--open`**: through LaunchServices, as a user's click would (`open -n`).
  The app has no terminal, `/` as its folder and its own environment, so its
  output is lost unless `--stdout <file>` and `--stderr <file>` name files
  (relative paths are the tool's folder's). `--wait` waits for it to exit
  (`open -W`), but the app's exit code is not reported: `open -W` exits 0
  whatever the app returns (`--run` reports it). The app is the process
  macOS asks about for privacy grants (Local Network); that grant follows the
  bundle id and survives ad hoc rebuilds.
- **`--run`**: runs `Contents/MacOS/<exe>` in this terminal, stdout and stderr
  in view, and fails if it exits with an error. It has the bundle's id, but
  the terminal is the process macOS asks about for privacy grants, so a LAN
  request uses the terminal's grant.
- **The proof launch** (F-559): `--open --wait --record-assertions`, or
  `--launch` for the three.
  - `open -n -W`, with no role pin (no `taskpolicy`, no priority wrapper):
    the app runs at the role LaunchServices gives it, and each reading
    records `ps -o pri,nice` (read with the check that the app still runs).
    `pri` is the app's highest current thread priority at that moment,
    boosts included, not the base its role gives it: it moves between
    readings, and one high value does not prove a launch had no role pin.
  - `open` is waited for on a thread of its own: between two readings the
    tool sleeps until the next one is due or `open` returns, and never
    wakes in between.
  - A separate `caffeinate -d` keeps the display awake, so the app never needs
    to. It watches the tool's pid (`-w`), so it ends with the tool even when
    the tool is killed.
  - `pmset -g assertions` is read when the app's pid appears, then every 5 s
    while it runs (`--record-every <s>`, at most 86400; 0 reads once). Every
    reading is judged: no assertion owned by, or made for, the app's pid. The
    control: caffeinate's own `PreventUserIdleDisplaySleep` must be in each
    reading. A timed run that wants few readings is better served by a long
    interval (one reading after warm-up, the next after the timed window)
    than by 0, which reads once, about 90 ms after the launch.
  - `<Name>.launch.txt` beside the bundle holds the signed CDHash, the
    running code's and whether the two are the same, a line per reading, the
    verdict, and the first, the last and any failing reading whole. The
    running code's hash is read after the first reading with `codesign -d`
    on the app's pid, which reads the file now at the app's path, and
    confirmed with `codesign --verify` on the pid, which fails when that
    file is not what the app runs (a bundle rebuilt under it); the record
    then says why it was not read. It is
    written after every reading with a provisional verdict (`RUNNING`, or the
    `FAIL` at once), so a tool that is killed part way leaves what it read; a
    failing reading is also printed on stderr. A reading that cannot be taken
    (`ps` or `pmset` failing), or an app pid not seen within 20 s, stops the
    readings and makes the run INCONCLUSIVE: the record says so at once
    (`INCONCLUSIVE so far`), a line on stderr names the reason, and the app is
    still waited for.
  - The app's output goes to the `--stdout`/`--stderr` files, or to
    `<Name>.stdout.txt` and `<Name>.stderr.txt` beside the record; the
    record and those two are removed before each launch. The record lists the
    `--env` names, never their values. A failing verdict, an app gone before
    a reading saw it running, a reading that could not be taken, or an `open`
    that failed or ended early fails the run.

## Signing recipe

**Now: development, ad hoc.** `codesign --force --sign -` signs with no
identity. The bundle runs on the machine that built it; Gatekeeper refuses it
elsewhere. An ad hoc signature names the code by its hash (the CDHash the tool
prints). Signing is deterministic, so a run where cargo did not relink keeps the
hash; but cargo's dev profile builds incrementally, and an incremental relink
makes new bytes even from the same source (a touched file, a branch switched and
back); with `CARGO_INCREMENTAL=0` a rebuild of the same source keeps the hash.
So the Keychain is expected to ask again for a rebuild's access to an item it
made (`kui-host`'s `bundle_probe` example reads it). The Local Network grant is
not keyed by the hash: it follows the bundle id and survives ad hoc rebuilds.
When checking it, use a LAN host that is not the default gateway (requests to
the gateway need no grant, so a router check proves nothing); until the user
answers the prompt, every connect fails at once with os error 65
(`No route to host`), a "not allowed yet" rather than a dead host. To keep the
Keychain's access across rebuilds, sign with a stable identity: an Apple
Development one if you have it, or a self-signed code-signing certificate made
once in Keychain Access (Certificate Assistant, Create a Certificate: identity
type Self Signed Root, certificate type Code Signing):

```sh
security find-identity -v -p codesigning           # the identities you have
cargo kui-bundle -p my-app --sign "KUI Dev"        # the certificate's name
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
