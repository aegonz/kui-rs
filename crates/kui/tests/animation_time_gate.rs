//! Animation-time gate.
//!
//! Asserts two framework invariants:
//!
//! 1. `Instant::now()` does **not** appear in production code inside
//!    `crates/kui/src/animation/` or `crates/kui/src/composites/`. The
//!    single allowed call site is [`SystemAnimationClock::now`] in
//!    `animation/clock.rs`, which IS the blessed root: every other
//!    production timestamp must flow from there through
//!    `SchedulerBinding::current_frame_time()` or a `LayoutContext` /
//!    `BuildContext` / `RenderContext::animation_time()` accessor.
//! 2. Symbols deleted by the Flutter-shape animation rewrite —
//!    [`ElementAnimator<T>`], [`AnimatableField<T>`], and
//!    [`AnimatedValue<T>`] — do **not** reappear under
//!    `crates/kui/src/`. The push-based [`AnimationController`] +
//!    [`Tween<T>`] + [`AnimatedField<T>`] surface is the only sanctioned
//!    replacement; reintroducing the legacy pull-based wrappers would
//!    rewind the architecture in a way the type system alone cannot
//!    prevent (the symbols vanished, but a contributor could plausibly
//!    re-add them and feel they were filling a missing primitive).
//!
//! Tests inside `#[cfg(test)] mod tests { … }` are exempt: a unit test
//! routinely needs a wall-clock instant for `FakeAnimationClock::new`
//! or as an arbitrary epoch.
//!
//! Running this as part of `cargo test` makes the gate fail fast inside
//! the normal pipeline — no separate shell script required. Adding a
//! new `Instant::now()` to an animation file, or reintroducing one of
//! the deleted symbols, should fail this test.

use std::fs;
use std::path::{Path, PathBuf};

/// Subdirectories under `crates/kui/src/` that are subject to the gate.
const GATED_SUBTREES: &[&str] = &["animation", "composites"];

/// Production sites that the gate explicitly permits. Adding to this
/// list is a deliberate exception — every entry must be the blessed
/// system-time root or a comment, not an animation-path consumer.
const ALLOWED_PRODUCTION_SITES: &[(&str, u32)] = &[
    // The clock trait's production impl. Every other animation site must
    // sample time through `AnimationClock::now`, not call `Instant::now`
    // directly.
    ("animation/clock.rs", 22),
];

#[test]
fn instant_now_does_not_leak_into_animation_production_code() {
    let src_root = src_root();
    let mut offenders: Vec<String> = Vec::new();

    for subtree in GATED_SUBTREES {
        let dir = src_root.join(subtree);
        let mut files: Vec<PathBuf> = Vec::new();
        collect_rust_files(&dir, &mut files);
        for file in &files {
            let body = match fs::read_to_string(file) {
                Ok(s) => s,
                Err(e) => {
                    offenders.push(format!("could not read {}: {e}", file.display()));
                    continue;
                }
            };
            for hit in find_production_instant_now(&body) {
                let rel = relative_to(file, &src_root);
                if is_allowed(&rel, hit.line) {
                    continue;
                }
                offenders.push(format!(
                    "{}:{}: production `Instant::now()` is forbidden in `{}/`",
                    rel.display(),
                    hit.line,
                    subtree,
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "Animation-time gate violated. Every production timestamp in animation/ \
         and composites/ must flow through SchedulerBinding or an animation_time() \
         accessor — never Instant::now(). Offenders:\n{}",
        offenders.join("\n"),
    );
}

#[derive(Debug)]
struct Hit {
    line: u32,
}

/// Scan `body` for `Instant::now()` calls outside of `#[cfg(test)]`
/// modules. Returns the 1-based line numbers of any production hits.
fn find_production_instant_now(body: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    let mut test_mod_depth: u32 = 0;
    let mut brace_depth_when_entered_test: Vec<u32> = Vec::new();
    let mut current_depth: u32 = 0;
    let mut pending_test_attr = false;

    for (idx, line) in body.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = line.trim();

        // Count braces to track nesting. We update *after* recording
        // the test-mod entry so the entry brace itself reads at the
        // outer depth.
        let opens = line.matches('{').count() as u32;
        let closes = line.matches('}').count() as u32;

        let line_starts_mod = trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ");
        let line_is_test_attr =
            trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(any(test");

        if pending_test_attr && line_starts_mod {
            // The attribute is being consumed by a `mod` declaration.
            if trimmed.ends_with(';') {
                // `mod foo;` — a separate test file. Tests in sibling
                // `tests.rs` files are already excluded by filename.
                pending_test_attr = false;
            } else if line.contains('{') {
                test_mod_depth += 1;
                brace_depth_when_entered_test.push(current_depth);
                pending_test_attr = false;
            }
        } else if pending_test_attr && !trimmed.is_empty() && !line_is_test_attr {
            // The attribute applied to something other than a module
            // (e.g. a fn or struct). Clear the pending flag — only
            // module-level `#[cfg(test)]` gates whole blocks of code.
            pending_test_attr = false;
        }

        // Check for a `#[cfg(test)]` attribute. Setting this *after*
        // the consumption check above ensures we don't clear the flag
        // on the same iteration that set it.
        if line_is_test_attr {
            pending_test_attr = true;
        }

        // Record `Instant::now()` hits at the current depth, unless we
        // are inside a test module.
        if test_mod_depth == 0 && line.contains("Instant::now()") {
            // Skip pure comment lines.
            let code_part = line.split("//").next().unwrap_or(line);
            if code_part.contains("Instant::now()") {
                hits.push(Hit { line: line_no });
            }
        }

        // Update brace depth tracking for this line.
        current_depth = current_depth.saturating_add(opens);
        current_depth = current_depth.saturating_sub(closes);

        // If we exited a test module (depth fell back through its entry
        // point), pop it.
        while let Some(&entry_depth) = brace_depth_when_entered_test.last() {
            if current_depth <= entry_depth {
                brace_depth_when_entered_test.pop();
                test_mod_depth -= 1;
            } else {
                break;
            }
        }
    }

    hits
}

fn is_allowed(rel: &Path, line: u32) -> bool {
    let rel_str = rel.to_string_lossy();
    ALLOWED_PRODUCTION_SITES
        .iter()
        .any(|(path, allowed_line)| rel_str == *path && *allowed_line == line)
}

fn collect_rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.file_type() else {
            continue;
        };
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.starts_with('.') {
            continue;
        }
        if meta.is_dir() {
            // Skip whole `tests/` subdirectories — they're cluster files
            // for an originally-monolithic `tests.rs`, split for size.
            if name.eq_ignore_ascii_case("tests") {
                continue;
            }
            collect_rust_files(&path, out);
        } else if Path::new(name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("rs"))
            && !name.eq_ignore_ascii_case("tests.rs")
        {
            out.push(path);
        }
    }
}

fn relative_to(file: &Path, root: &Path) -> PathBuf {
    file.strip_prefix(root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| file.to_path_buf())
}

fn src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Symbols deleted by the Flutter-shape animation rewrite. The
/// production tree under `crates/kui/src/` must not reintroduce any of
/// them. The check is textual rather than type-driven because the whole
/// point is to fail when a contributor (or a future migration) creates
/// the symbol again — which by definition would make the type system
/// accept it.
const DELETED_SYMBOLS: &[&str] = &[
    "ElementAnimator",
    "AnimatableField",
    "AnimatedValue",
    // Pull-sample momentum primitives, removed by Phase 0 of the
    // Flutter parity plan. Replaced by `AnimationController` per axis
    // inside `MomentumState`, with controller listeners pushing offset
    // updates rather than scroll surfaces sampling per layout.
    "AxisTween",
    "AxisDecay",
    // The `Timeline` pull-sample helper was also deleted in Phase 0.
    "Timeline",
];

/// Method names whose presence anywhere in production animation/scroll
/// code is a pull-sample tell. Each indicates a host that reads
/// animation state by sampling at a specific instant — exactly the
/// pattern the push-based controller architecture replaces. Keep this
/// list in lockstep with the methods deleted in Phase 0.
const DELETED_PULL_METHODS: &[&str] = &[
    "tick_momentum",  // owner.layout: pull-sample momentum
    "value_at",       // simulation/animator: pull-sample at an instant
    "is_settled",     // axis decay: pull-test settle at an instant
    "current_offset", // momentum: pull-sample fallback
];

/// Compatibility-era animation API fragments removed by the spec-fidelity
/// hard cut. Source comments are exempt; production declarations and calls
/// are not.
const DELETED_ANIMATION_IDENTIFIERS: &[&str] = &[
    "AnimationKind",
    "AnimationRepeat",
    "TweenAnimatable",
    "AnimatableExt",
    "Lerp",
    "CurveTween",
    "ConstantTween",
    "IntTween",
    "FadeAnimator",
];

const DELETED_ANIMATION_FRAGMENTS: &[&str] = &[
    "AnimationSpec::new",
    "AnimationSpec::duration",
    "AnimationSpec::curve",
    "AnimationSpec::kind",
    "AnimationSpec::effective",
    "AnimationSpec::spring_physical",
    "Curve::Spring",
    "with_defaults",
    "set_default_duration",
    "set_default_curve",
    "animate_with_boxed",
    "set_continuous",
    "AnimationController::forward",
    "AnimationController::reverse",
    "AnimationController::fling",
    "fn opacity_at(",
];

/// Declarations that are forbidden specifically in the canonical controller
/// module. Receiver calls such as `controller.forward()` cannot be identified
/// reliably from text alone, so the gate prevents the removed methods (and
/// the removed controller-local interpolation trait) from being declared in
/// the first place. Qualified call sites remain covered by
/// [`DELETED_ANIMATION_FRAGMENTS`].
const DELETED_CONTROLLER_DECLARATIONS: &[&str] = &[
    "fn forward(",
    "fn reverse(",
    "fn fling(",
    "trait Animatable",
];

#[test]
fn deleted_animation_compatibility_api_does_not_reappear() {
    let src_root = src_root();
    let mut files = Vec::new();
    collect_rust_files(&src_root, &mut files);
    let mut offenders = Vec::new();

    for file in &files {
        let body = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("could not read {}: {error}", file.display()));
        let relative = relative_to(file, &src_root);
        let is_controller_module = relative == Path::new("animation/controller.rs");
        let hits = find_deleted_animation_api_uses(&body, is_controller_module)
            .into_iter()
            .chain(find_animation_contract_violations(&relative, &body));
        for hit in hits {
            offenders.push(format!(
                "{}:{}: deleted animation API `{}` reintroduced",
                relative.display(),
                hit.line,
                hit.symbol,
            ));
        }
    }

    assert!(
        offenders.is_empty(),
        "The animation hard cut permits no compatibility layer. Offenders:\n{}",
        offenders.join("\n"),
    );
}

#[test]
fn deleted_pull_based_symbols_do_not_reappear() {
    let src_root = src_root();
    let mut files: Vec<PathBuf> = Vec::new();
    collect_rust_files(&src_root, &mut files);

    let mut offenders: Vec<String> = Vec::new();
    for file in &files {
        let body = match fs::read_to_string(file) {
            Ok(s) => s,
            Err(e) => {
                offenders.push(format!("could not read {}: {e}", file.display()));
                continue;
            }
        };
        for hit in find_deleted_symbol_uses(&body) {
            let rel = relative_to(file, &src_root);
            offenders.push(format!(
                "{}:{}: deleted symbol `{}` reintroduced",
                rel.display(),
                hit.line,
                hit.symbol,
            ));
        }
    }

    assert!(
        offenders.is_empty(),
        "Deleted pull-based animation symbols must not reappear in \
         crates/kui/src/. The push-based AnimationController + Tween + \
         AnimatedField surface is the only sanctioned replacement. \
         Offenders:\n{}",
        offenders.join("\n"),
    );
}

/// Gate: animation/scroll production code must not declare a function
/// whose name appears in [`DELETED_PULL_METHODS`]. These are method
/// names that, by their nature, sample animation state at a specific
/// instant — exactly the pull pattern Phase 0 destroyed. The gate is
/// signature-based (scans for `fn <name>(`); it does NOT flag
/// `fn consume_xyz()` etc. that happen to *take* `Instant` parameters
/// for legitimate wall-clock reasons.
#[test]
fn deleted_pull_methods_do_not_reappear_in_animation_paths() {
    let src_root = src_root();
    let gated_dirs = ["animation", "composites"];
    let mut offenders: Vec<String> = Vec::new();
    for subtree in &gated_dirs {
        let dir = src_root.join(subtree);
        let mut files: Vec<PathBuf> = Vec::new();
        collect_rust_files(&dir, &mut files);
        for file in &files {
            let body = match fs::read_to_string(file) {
                Ok(s) => s,
                Err(e) => {
                    offenders.push(format!("could not read {}: {e}", file.display()));
                    continue;
                }
            };
            for hit in find_deleted_pull_method_decls(&body) {
                let rel = relative_to(file, &src_root);
                offenders.push(format!(
                    "{}:{}: declared `fn {}` — Phase 0 deleted this pull-sample method",
                    rel.display(),
                    hit.line,
                    hit.symbol,
                ));
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "Pull-sample method gate violated. Phase 0 of the Flutter parity \
         plan deleted `tick_momentum`, `value_at`, `is_settled`, and \
         `current_offset` from animation/scroll paths in favor of \
         controller-driven listener writes. Don't reintroduce them. \
         Offenders:\n{}",
        offenders.join("\n"),
    );
}

#[derive(Debug)]
struct SymbolHit {
    line: u32,
    symbol: &'static str,
}

/// Scan `body` for reintroduction of a [`DELETED_SYMBOLS`] identifier
/// in production code. Comments and `#[cfg(test)] mod` blocks are
/// exempt — test fixtures, doc strings, and historical references in
/// rustdoc all routinely mention the old names without re-introducing
/// the types.
fn find_deleted_symbol_uses(body: &str) -> Vec<SymbolHit> {
    let mut hits = Vec::new();
    let mut test_mod_depth: u32 = 0;
    let mut brace_depth_when_entered_test: Vec<u32> = Vec::new();
    let mut current_depth: u32 = 0;
    let mut pending_test_attr = false;

    for (idx, line) in body.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = line.trim();

        let opens = line.matches('{').count() as u32;
        let closes = line.matches('}').count() as u32;

        let line_starts_mod = trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ");
        let line_is_test_attr =
            trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(any(test");

        if pending_test_attr && line_starts_mod {
            if trimmed.ends_with(';') {
                pending_test_attr = false;
            } else if line.contains('{') {
                test_mod_depth += 1;
                brace_depth_when_entered_test.push(current_depth);
                pending_test_attr = false;
            }
        } else if pending_test_attr && !trimmed.is_empty() && !line_is_test_attr {
            pending_test_attr = false;
        }
        if line_is_test_attr {
            pending_test_attr = true;
        }

        if test_mod_depth == 0 {
            let code_part = strip_line_comment(line);
            for symbol in DELETED_SYMBOLS {
                if contains_ident(code_part, symbol) {
                    hits.push(SymbolHit {
                        line: line_no,
                        symbol,
                    });
                }
            }
        }

        current_depth = current_depth.saturating_add(opens);
        current_depth = current_depth.saturating_sub(closes);
        while let Some(&entry_depth) = brace_depth_when_entered_test.last() {
            if current_depth <= entry_depth {
                brace_depth_when_entered_test.pop();
                test_mod_depth -= 1;
            } else {
                break;
            }
        }
    }

    hits
}

/// Scan for the complete animation-spec-fidelity hard-cut inventory in
/// production code. Identifier-shaped types use token boundaries while API
/// call/declaration fragments use exact text. Inline `#[cfg(test)]` modules
/// and line comments remain available for migration fixtures and historical
/// documentation.
fn find_deleted_animation_api_uses(body: &str, is_controller_module: bool) -> Vec<SymbolHit> {
    let mut hits = Vec::new();
    let mut test_mod_depth: u32 = 0;
    let mut brace_depth_when_entered_test: Vec<u32> = Vec::new();
    let mut current_depth: u32 = 0;
    let mut pending_test_attr = false;

    for (idx, line) in body.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = line.trim();
        let opens = line.matches('{').count() as u32;
        let closes = line.matches('}').count() as u32;
        let line_starts_mod = trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ");
        let line_is_test_attr =
            trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(any(test");

        if pending_test_attr && line_starts_mod {
            if trimmed.ends_with(';') {
                pending_test_attr = false;
            } else if line.contains('{') {
                test_mod_depth += 1;
                brace_depth_when_entered_test.push(current_depth);
                pending_test_attr = false;
            }
        } else if pending_test_attr && !trimmed.is_empty() && !line_is_test_attr {
            pending_test_attr = false;
        }
        if line_is_test_attr {
            pending_test_attr = true;
        }

        if test_mod_depth == 0 {
            let code = strip_line_comment(line);
            for fragment in DELETED_ANIMATION_FRAGMENTS {
                if code.contains(fragment) {
                    hits.push(SymbolHit {
                        line: line_no,
                        symbol: fragment,
                    });
                }
            }
            for identifier in DELETED_ANIMATION_IDENTIFIERS {
                if contains_ident(code, identifier) {
                    hits.push(SymbolHit {
                        line: line_no,
                        symbol: identifier,
                    });
                }
            }
            if is_controller_module {
                for declaration in DELETED_CONTROLLER_DECLARATIONS {
                    if code.contains(declaration) {
                        hits.push(SymbolHit {
                            line: line_no,
                            symbol: declaration,
                        });
                    }
                }
            }
        }

        current_depth = current_depth.saturating_add(opens);
        current_depth = current_depth.saturating_sub(closes);
        while let Some(&entry_depth) = brace_depth_when_entered_test.last() {
            if current_depth <= entry_depth {
                brace_depth_when_entered_test.pop();
                test_mod_depth -= 1;
            } else {
                break;
            }
        }
    }

    hits
}

/// Enforce hard-cut contracts that require knowing which module and owning
/// API an otherwise-common identifier belongs to. The broad scanner above
/// catches removed exported names and qualified calls; this scanner catches
/// unused declarations, extension-trait resurrection, and signature drift
/// that a call-site-only search cannot see.
fn find_animation_contract_violations(relative: &Path, body: &str) -> Vec<SymbolHit> {
    let production = production_code_without_test_modules(body);
    let compact: String = production
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let mut hits = Vec::new();

    if relative.starts_with("animation") {
        hits.extend(find_trait_method_declarations(
            &production,
            &["forward", "reverse", "fling"],
        ));
    }

    if relative == Path::new("animation/definition.rs") {
        hits.extend(find_inherent_method_declarations(
            &production,
            "AnimationSpec",
            &[
                "new",
                "duration",
                "curve",
                "kind",
                "effective",
                "spring_physical",
            ],
        ));
    }

    if relative == Path::new("animation/controller.rs") {
        hits.extend(find_inherent_method_declarations(
            &production,
            "AnimationController",
            &[
                "with_defaults",
                "forward",
                "reverse",
                "fling",
                "set_default_duration",
                "set_default_curve",
                "animate_with_boxed",
                "set_continuous",
            ],
        ));
        if compact.contains("traitAnimatable") {
            hits.push(SymbolHit {
                line: line_containing(&production, "trait Animatable"),
                symbol: "controller-local Animatable",
            });
        }
    }

    if relative == Path::new("animation/curve.rs")
        && (!compact.contains("pubstructCurve(CurveKind);")
            || compact.contains("pubenumCurve")
            || compact.contains("Spring(Spring)"))
    {
        hits.push(SymbolHit {
            line: line_containing(&production, "Curve"),
            symbol: "legacy Curve shape",
        });
    }

    if relative == Path::new("composites/pulse_opacity.rs") {
        hits.extend(find_pulse_contract_violations(&production, &compact));
    }

    if relative == Path::new("component/layout/effects/animated_opacity.rs")
        && !compact.contains("pubfnnew(content:Content,opacity:f32,animation:AnimationSpec)->Self")
    {
        hits.push(SymbolHit {
            line: line_containing(&production, "fn new"),
            symbol: "AnimatedOpacity::new signature",
        });
    }

    if relative == Path::new("composites/tween_animation_builder.rs")
        && !compact.contains(
            "pubfnnew(target:T,animation:AnimationSpec,channel:AnimationChannel,build:B)->Self",
        )
    {
        hits.push(SymbolHit {
            line: line_containing(&production, "fn new"),
            symbol: "TweenAnimationBuilder::new signature",
        });
    }

    hits
}

fn find_pulse_contract_violations(production: &str, compact: &str) -> Vec<SymbolHit> {
    let mut hits = Vec::new();
    for (line_index, line) in production.lines().enumerate() {
        if contains_ident(line, "half_period") {
            hits.push(SymbolHit {
                line: (line_index + 1) as u32,
                symbol: "half_period",
            });
        }
        if line.contains("duration: Duration") {
            hits.push(SymbolHit {
                line: (line_index + 1) as u32,
                symbol: "PulseOpacity duration field",
            });
        }
        if line.contains("curve: Curve") {
            hits.push(SymbolHit {
                line: (line_index + 1) as u32,
                symbol: "PulseOpacity curve field",
            });
        }
    }
    for hit in find_inherent_method_declarations(
        production,
        "PulseOpacity",
        &["half_period", "period", "duration", "curve"],
    ) {
        let symbol = match hit.symbol {
            "half_period" => "PulseOpacity::half_period",
            "period" => "PulseOpacity::period",
            "duration" => "PulseOpacity::duration",
            "curve" => "PulseOpacity::curve",
            _ => unreachable!("scanner requested only removed pulse shapers"),
        };
        hits.push(SymbolHit {
            line: hit.line,
            symbol,
        });
    }
    for (required, symbol) in [
        (
            "fnanimation(mutself,animation:AnimationSpec)->Self",
            "PulseOpacity::animation signature",
        ),
        (
            "authored_animation:AnimationSpec",
            "PulseOpacity authored spec storage",
        ),
        (
            "resolved_animation:Option<ResolvedAnimationSpec>",
            "PulseOpacity resolved spec storage",
        ),
    ] {
        if !compact.contains(required) {
            hits.push(SymbolHit { line: 1, symbol });
        }
    }
    hits
}

fn production_code_without_test_modules(body: &str) -> String {
    let mut production = String::with_capacity(body.len());
    let mut test_mod_depth: u32 = 0;
    let mut brace_depth_when_entered_test = Vec::new();
    let mut current_depth: u32 = 0;
    let mut pending_test_attr = false;

    for line in body.lines() {
        let trimmed = line.trim();
        let opens = line.matches('{').count() as u32;
        let closes = line.matches('}').count() as u32;
        let line_starts_mod = trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ");
        let line_is_test_attr =
            trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(any(test");

        if pending_test_attr && line_starts_mod {
            if trimmed.ends_with(';') {
                pending_test_attr = false;
            } else if line.contains('{') {
                test_mod_depth += 1;
                brace_depth_when_entered_test.push(current_depth);
                pending_test_attr = false;
            }
        } else if pending_test_attr && !trimmed.is_empty() && !line_is_test_attr {
            pending_test_attr = false;
        }
        if line_is_test_attr {
            pending_test_attr = true;
        }

        if test_mod_depth == 0 {
            production.push_str(strip_line_comment(line));
        }
        production.push('\n');

        current_depth = current_depth.saturating_add(opens);
        current_depth = current_depth.saturating_sub(closes);
        while let Some(&entry_depth) = brace_depth_when_entered_test.last() {
            if current_depth <= entry_depth {
                brace_depth_when_entered_test.pop();
                test_mod_depth -= 1;
            } else {
                break;
            }
        }
    }

    production
}

fn find_inherent_method_declarations(
    production: &str,
    owner: &str,
    methods: &[&'static str],
) -> Vec<SymbolHit> {
    find_methods_in_blocks(production, methods, |line| {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        compact.starts_with("impl") && contains_ident(line, owner) && !compact.contains("for")
    })
}

fn find_trait_method_declarations(production: &str, methods: &[&'static str]) -> Vec<SymbolHit> {
    find_methods_in_blocks(production, methods, |line| {
        let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
        compact.starts_with("trait")
            || compact.starts_with("pubtrait")
            || compact.starts_with("unsafetrait")
            || compact.starts_with("pubunsafetrait")
    })
}

fn find_methods_in_blocks(
    production: &str,
    methods: &[&'static str],
    starts_block: impl Fn(&str) -> bool,
) -> Vec<SymbolHit> {
    let mut hits = Vec::new();
    let mut current_depth = 0_u32;
    let mut pending_block = false;
    let mut block_entry_depth = None;

    for (line_index, line) in production.lines().enumerate() {
        if block_entry_depth.is_none() && starts_block(line.trim()) {
            pending_block = true;
        }
        if pending_block && line.contains('{') {
            block_entry_depth = Some(current_depth);
            pending_block = false;
        }

        if block_entry_depth.is_some() {
            let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
            for &method in methods {
                if compact.contains(&format!("fn{method}(")) {
                    hits.push(SymbolHit {
                        line: (line_index + 1) as u32,
                        symbol: method,
                    });
                }
            }
        }

        current_depth = current_depth.saturating_add(line.matches('{').count() as u32);
        current_depth = current_depth.saturating_sub(line.matches('}').count() as u32);
        if block_entry_depth.is_some_and(|entry| current_depth <= entry) {
            block_entry_depth = None;
        }
    }

    hits
}

fn line_containing(production: &str, needle: &str) -> u32 {
    production
        .lines()
        .position(|line| line.contains(needle))
        .map_or(1, |index| (index + 1) as u32)
}

/// Return the portion of `line` before any `//` line comment. Doc
/// comments (`///`, `//!`) are line comments too — historical mentions
/// of deleted symbols in rustdoc are fine.
fn strip_line_comment(line: &str) -> &str {
    line.split("//").next().unwrap_or(line)
}

/// Scan `body` for declarations of any [`DELETED_PULL_METHODS`] method
/// — matching the pattern `fn <name>(` in production code outside
/// `#[cfg(test)] mod` blocks.
fn find_deleted_pull_method_decls(body: &str) -> Vec<SymbolHit> {
    let mut hits = Vec::new();
    let mut test_mod_depth: u32 = 0;
    let mut brace_depth_when_entered_test: Vec<u32> = Vec::new();
    let mut current_depth: u32 = 0;
    let mut pending_test_attr = false;

    for (idx, line) in body.lines().enumerate() {
        let line_no = (idx + 1) as u32;
        let trimmed = line.trim();
        let opens = line.matches('{').count() as u32;
        let closes = line.matches('}').count() as u32;

        let line_starts_mod = trimmed.starts_with("mod ") || trimmed.starts_with("pub mod ");
        let line_is_test_attr =
            trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(any(test");

        if pending_test_attr && line_starts_mod {
            if trimmed.ends_with(';') {
                pending_test_attr = false;
            } else if line.contains('{') {
                test_mod_depth += 1;
                brace_depth_when_entered_test.push(current_depth);
                pending_test_attr = false;
            }
        } else if pending_test_attr && !trimmed.is_empty() && !line_is_test_attr {
            pending_test_attr = false;
        }
        if line_is_test_attr {
            pending_test_attr = true;
        }

        if test_mod_depth == 0 {
            let code = strip_line_comment(line);
            for method in DELETED_PULL_METHODS {
                let needle_a = format!("fn {method}(");
                let needle_b = format!("fn {method}<");
                if code.contains(&needle_a) || code.contains(&needle_b) {
                    hits.push(SymbolHit {
                        line: line_no,
                        symbol: method,
                    });
                }
            }
        }

        current_depth = current_depth.saturating_add(opens);
        current_depth = current_depth.saturating_sub(closes);
        while let Some(&entry_depth) = brace_depth_when_entered_test.last() {
            if current_depth <= entry_depth {
                brace_depth_when_entered_test.pop();
                test_mod_depth -= 1;
            } else {
                break;
            }
        }
    }
    hits
}

/// Whether `haystack` contains `needle` as a standalone identifier
/// (alphanumeric or `_` boundary characters on either side don't
/// count). Prevents the symbol `AnimatedValue` from being flagged
/// inside something like `MyAnimatedValueAdapter`.
fn contains_ident(haystack: &str, needle: &str) -> bool {
    let mut search_from = 0;
    while let Some(rel) = haystack[search_from..].find(needle) {
        let start = search_from + rel;
        let end = start + needle.len();
        let before_ok = start
            .checked_sub(1)
            .and_then(|i| haystack.as_bytes().get(i))
            .is_none_or(|b| !is_ident_byte(*b));
        let after_ok = haystack
            .as_bytes()
            .get(end)
            .is_none_or(|b| !is_ident_byte(*b));
        if before_ok && after_ok {
            return true;
        }
        search_from = end;
    }
    false
}

#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod self_tests {
    //! Negative-control tests for the scanner: a string that *would*
    //! trigger the gate in production code must produce a hit, and a
    //! string inside a `#[cfg(test)]` module must not.

    use std::path::Path;

    use super::find_production_instant_now;

    const FIXTURE_PRODUCTION_HIT: &str = "\
fn make_clock() -> Foo {
    Foo::new(Instant::now())
}
";

    const FIXTURE_INSIDE_TEST_MOD: &str = "\
pub fn prod() -> i32 { 7 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn it_works() {
        let t = Instant::now();
        assert!(t > Instant::now() - std::time::Duration::from_secs(1));
    }
}
";

    const FIXTURE_COMMENT_ONLY: &str = "\
/// Sets the timestamp (production: real `Instant::now()` once per frame; tests: …).
pub fn frob() {}
";

    const FIXTURE_NESTED_TEST_MOD: &str = "\
#[cfg(test)]
mod tests {
    mod nested {
        fn inner() {
            let _ = Instant::now();
        }
    }
}
";

    const FIXTURE_PROD_THEN_TEST: &str = "\
fn prod() {
    let _ = Instant::now(); // line 2 — production hit
}

#[cfg(test)]
mod tests {
    fn helper() {
        let _ = Instant::now(); // line 8 — exempt
    }
}
";

    #[test]
    fn flags_production_call() {
        let hits = find_production_instant_now(FIXTURE_PRODUCTION_HIT);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 2);
    }

    #[test]
    fn ignores_calls_inside_cfg_test_mod() {
        let hits = find_production_instant_now(FIXTURE_INSIDE_TEST_MOD);
        assert!(hits.is_empty(), "got hits: {hits:?}");
    }

    #[test]
    fn ignores_calls_in_comments() {
        let hits = find_production_instant_now(FIXTURE_COMMENT_ONLY);
        assert!(hits.is_empty(), "got hits: {hits:?}");
    }

    #[test]
    fn ignores_nested_modules_inside_test_mod() {
        let hits = find_production_instant_now(FIXTURE_NESTED_TEST_MOD);
        assert!(hits.is_empty(), "got hits: {hits:?}");
    }

    #[test]
    fn separates_production_from_test_segments() {
        let hits = find_production_instant_now(FIXTURE_PROD_THEN_TEST);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].line, 2);
    }

    use super::{
        contains_ident, find_animation_contract_violations, find_deleted_animation_api_uses,
        find_deleted_symbol_uses,
    };

    const FIXTURE_DELETED_SYMBOL_PROD: &str = "\
pub struct Foo {
    inner: ElementAnimator<f32>,
}
";

    const FIXTURE_DELETED_SYMBOL_IN_COMMENT: &str = "\
/// Replaces the previous `AnimatableField<T>` usage.
pub struct Bar;
";

    const FIXTURE_DELETED_SYMBOL_IN_TESTS: &str = "\
pub struct Bar;

#[cfg(test)]
mod tests {
    fn it() {
        let _ = AnimatedValue::<f32>::new(0.0);
    }
}
";

    const FIXTURE_DELETED_SYMBOL_INSIDE_LARGER_NAME: &str = "\
pub struct ElementAnimatorAdapter;
pub struct MyAnimatedValueWrapper;
";

    const FIXTURE_DELETED_ANIMATION_API_PROD: &str = "\
pub fn install(controller: &AnimationController) {
    let _ = AnimationSpec::new(Duration::ZERO, Curve::Linear);
    controller.animate_with_boxed(simulation);
    let _: Option<CurveTween> = None;
}
";

    const FIXTURE_DELETED_CONTROLLER_DECLARATIONS: &str = "\
impl AnimationController {
    pub fn forward(&self) {}
}

trait Animatable<T> {}
";

    const FIXTURE_UNUSED_OLD_SPEC_DECLARATIONS: &str = "\
impl AnimationSpec {
    pub fn duration(&self) -> Duration { Duration::ZERO }
    pub fn curve(&self) -> Curve { Curve::Linear }
    pub fn effective(&self) -> Option<Self> { None }
}
";

    const FIXTURE_LEGACY_CURVE_SHAPE: &str = "\
pub enum Curve {
    Linear,
    Spring(Spring),
}
";

    const FIXTURE_ANIMATION_EXTENSION_TRAIT: &str = "\
pub trait ControllerCompat {
    fn forward(&self);
    fn reverse(&self);
    fn fling(&self, velocity: f64);
}
";

    const FIXTURE_CONTROLLER_LOCAL_ANIMATABLE: &str = "\
pub trait Animatable<T> {
    fn lerp(&self, other: &Self, t: f32) -> T;
}
";

    const FIXTURE_PULSE_COLLAPSE: &str = "\
pub struct PulseOpacity<Content> {
    content: Content,
    half_period: Duration,
    curve: Curve,
}

impl<Content: View> PulseOpacity<Content> {
    pub fn new(content: Content) -> Self { todo!() }
    pub fn period(self, half_period: Duration) -> Self { todo!() }
    pub fn curve(self, curve: Curve) -> Self { todo!() }
}
";

    const FIXTURE_OLD_ANIMATED_OPACITY_CONSTRUCTOR: &str = "\
impl<Content: View> AnimatedOpacity<Content> {
    pub fn new(
        content: Content,
        opacity: f32,
        duration: Duration,
        curve: Curve,
    ) -> Self { todo!() }
}
";

    const FIXTURE_CANONICAL_ANIMATED_OPACITY_CONSTRUCTOR: &str = "\
impl<Content: View> AnimatedOpacity<Content> {
    pub fn new(content: Content, opacity: f32, animation: AnimationSpec) -> Self { todo!() }
}
";

    const FIXTURE_OLD_TWEEN_BUILDER_CONSTRUCTOR: &str = "\
impl<T, B, V> TweenAnimationBuilder<T, B, V> {
    pub fn new(target: T, duration: Duration, curve: Curve, build: B) -> Self { todo!() }
}
";

    const FIXTURE_DELETED_ANIMATION_API_IN_TESTS: &str = "\
pub fn production_is_clean() {}

#[cfg(test)]
mod tests {
    fn historical_compile_fixture() {
        let _ = AnimationSpec::spring_physical(Spring::default());
        let _: Option<IntTween> = None;
    }
}
";

    #[test]
    fn flags_deleted_symbol_in_production() {
        let hits = find_deleted_symbol_uses(FIXTURE_DELETED_SYMBOL_PROD);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].symbol, "ElementAnimator");
        assert_eq!(hits[0].line, 2);
    }

    #[test]
    fn ignores_deleted_symbol_in_doc_comment() {
        let hits = find_deleted_symbol_uses(FIXTURE_DELETED_SYMBOL_IN_COMMENT);
        assert!(hits.is_empty(), "got hits: {hits:?}");
    }

    #[test]
    fn ignores_deleted_symbol_in_cfg_test_block() {
        let hits = find_deleted_symbol_uses(FIXTURE_DELETED_SYMBOL_IN_TESTS);
        assert!(hits.is_empty(), "got hits: {hits:?}");
    }

    #[test]
    fn does_not_flag_substring_matches() {
        let hits = find_deleted_symbol_uses(FIXTURE_DELETED_SYMBOL_INSIDE_LARGER_NAME);
        assert!(hits.is_empty(), "got hits: {hits:?}");
    }

    #[test]
    fn contains_ident_respects_identifier_boundaries() {
        assert!(contains_ident("use ElementAnimator;", "ElementAnimator"));
        assert!(contains_ident(
            "pub fn x() -> ElementAnimator<f32> { … }",
            "ElementAnimator"
        ));
        assert!(!contains_ident(
            "pub struct ElementAnimatorAdapter;",
            "ElementAnimator"
        ));
        assert!(!contains_ident(
            "pub struct MyElementAnimator;",
            "ElementAnimator"
        ));
    }

    #[test]
    fn animation_hard_cut_scanner_flags_fragments_and_identifiers() {
        let hits = find_deleted_animation_api_uses(FIXTURE_DELETED_ANIMATION_API_PROD, false);
        assert_eq!(hits.len(), 3, "got hits: {hits:?}");
        assert_eq!(hits[0].symbol, "AnimationSpec::new");
        assert_eq!(hits[1].symbol, "animate_with_boxed");
        assert_eq!(hits[2].symbol, "CurveTween");
    }

    #[test]
    fn animation_hard_cut_scanner_flags_controller_declarations_only_in_controller_module() {
        let hits = find_deleted_animation_api_uses(FIXTURE_DELETED_CONTROLLER_DECLARATIONS, true);
        assert_eq!(hits.len(), 2, "got hits: {hits:?}");
        assert_eq!(hits[0].symbol, "fn forward(");
        assert_eq!(hits[1].symbol, "trait Animatable");

        let unrelated_module =
            find_deleted_animation_api_uses(FIXTURE_DELETED_CONTROLLER_DECLARATIONS, false);
        assert!(
            unrelated_module.is_empty(),
            "got hits: {unrelated_module:?}"
        );
    }

    #[test]
    fn animation_hard_cut_scanner_ignores_cfg_test_modules() {
        let hits = find_deleted_animation_api_uses(FIXTURE_DELETED_ANIMATION_API_IN_TESTS, false);
        assert!(hits.is_empty(), "got hits: {hits:?}");
    }

    #[test]
    fn module_aware_gate_flags_unused_old_animation_spec_declarations() {
        let hits = find_animation_contract_violations(
            Path::new("animation/definition.rs"),
            FIXTURE_UNUSED_OLD_SPEC_DECLARATIONS,
        );
        assert_eq!(hits.len(), 3, "got hits: {hits:?}");
    }

    #[test]
    fn module_aware_gate_flags_legacy_curve_shape() {
        let hits = find_animation_contract_violations(
            Path::new("animation/curve.rs"),
            FIXTURE_LEGACY_CURVE_SHAPE,
        );
        assert!(
            hits.iter().any(|hit| hit.symbol == "legacy Curve shape"),
            "got hits: {hits:?}"
        );
    }

    #[test]
    fn module_aware_gate_flags_controller_extension_methods_anywhere_in_animation() {
        let hits = find_animation_contract_violations(
            Path::new("animation/extensions.rs"),
            FIXTURE_ANIMATION_EXTENSION_TRAIT,
        );
        assert_eq!(hits.len(), 3, "got hits: {hits:?}");
    }

    #[test]
    fn module_aware_gate_flags_controller_local_animatable_duplicate() {
        let hits = find_animation_contract_violations(
            Path::new("animation/controller.rs"),
            FIXTURE_CONTROLLER_LOCAL_ANIMATABLE,
        );
        assert!(
            hits.iter()
                .any(|hit| hit.symbol == "controller-local Animatable"),
            "got hits: {hits:?}"
        );
    }

    #[test]
    fn module_aware_gate_flags_pulse_duration_curve_collapse() {
        let hits = find_animation_contract_violations(
            Path::new("composites/pulse_opacity.rs"),
            FIXTURE_PULSE_COLLAPSE,
        );
        for symbol in ["half_period", "PulseOpacity::period", "PulseOpacity::curve"] {
            assert!(
                hits.iter().any(|hit| hit.symbol == symbol),
                "missing {symbol}; got hits: {hits:?}"
            );
        }
    }

    #[test]
    fn module_aware_gate_pins_spec_native_wrapper_constructors() {
        let old_opacity = find_animation_contract_violations(
            Path::new("component/layout/effects/animated_opacity.rs"),
            FIXTURE_OLD_ANIMATED_OPACITY_CONSTRUCTOR,
        );
        assert!(
            old_opacity
                .iter()
                .any(|hit| hit.symbol == "AnimatedOpacity::new signature"),
            "got hits: {old_opacity:?}"
        );

        let canonical_opacity = find_animation_contract_violations(
            Path::new("component/layout/effects/animated_opacity.rs"),
            FIXTURE_CANONICAL_ANIMATED_OPACITY_CONSTRUCTOR,
        );
        assert!(
            canonical_opacity.is_empty(),
            "got hits: {canonical_opacity:?}"
        );

        let old_tween = find_animation_contract_violations(
            Path::new("composites/tween_animation_builder.rs"),
            FIXTURE_OLD_TWEEN_BUILDER_CONSTRUCTOR,
        );
        assert!(
            old_tween
                .iter()
                .any(|hit| hit.symbol == "TweenAnimationBuilder::new signature"),
            "got hits: {old_tween:?}"
        );
    }
}
