//! No crate calls what the oldest macOS that KUI runs on does not have.
//!
//! KUI's floor is the deployment target in `.cargo/config.toml`. objc2's
//! bindings carry the newest SDK's whole API and nothing about its
//! availability, so a call to a method above the floor builds without a
//! word, passes on a new Mac, and ends the process on an old one: an
//! unrecognized selector, or a symbol the loader cannot find. Clippy and
//! rustc cannot see it. The SDK's headers can: each declaration says since
//! when it exists (`API_AVAILABLE(macos(15.0))`). This test reads them for
//! the frameworks the crates use, and refuses a call or a name in any
//! crate's `src/` and `examples/` that is newer than the floor.
//!
//! A call that asks first (`respondsToSelector:`) is listed in
//! [`ASKED_FIRST`], with how.
//!
//! A name of KUI's own that only looks like one of theirs is listed in
//! [`KUI_NAMES`], with why.
//!
//! Method names are common words, and each SDK adds more, so a method call
//! is matched to the classes the same file names: `.text(` is no call to a
//! class the file never mentions. Each class gives the name the version of
//! its nearest declaration, its own or what it inherits; the call may be
//! on any of the file's classes, so the newest of those counts. A path
//! names its class (`NSScreen::screens`, `NSDictionary::<K, V>::new`). A
//! name in camel case that none of the file's classes has (KUI's own names
//! are in snake case) is called on an object whose class the file does not
//! name (`window.screen()`'s screen): it is looked up in every class, at
//! its oldest declaration. What this test therefore cannot tell:
//! - a call in one plain word on an object whose class the file does not
//!   name, unless the selector is written out (`msg_send!`, `sel!`);
//! - a camel-case name the file's classes lack that an unrelated class
//!   declared earlier, and a selector written out that two classes have:
//!   the oldest counts;
//! - a C function that objc2 gives a method's name (`CGColor::new_srgb`
//!   for `CGColorCreateSRGB`);
//! - a method whose behaviour changed, and what the packages KUI builds on
//!   call (winit, wgpu).
#![cfg(target_os = "macos")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A macOS version, major and minor.
type Version = (u32, u32);

/// The calls above the floor made only after asking for them: the file,
/// the name as the source writes it (every use of it in that file), the
/// version it came in, and how it asks.
const ASKED_FIRST: &[(&str, &str, Version, &str)] = &[(
    "crates/kui-host/src/app/locale_source.rs",
    "minimumGroupingDigits",
    (15, 0),
    "respondsToSelector, else read from what the formatter writes",
)];

/// Names of KUI's own that the reading takes for newer ones of the SDK's:
/// the file, the name, and why it is KUI's.
const KUI_NAMES: &[(&str, &str, &str)] = &[];

/// The frameworks whose headers are read: those objc2's packages bind, by
/// the package's name, and those linked by hand. A framework the crates
/// use that is not here fails the test.
const FRAMEWORKS: &[(&str, &str)] = &[
    ("objc2_app_kit", "AppKit"),
    ("objc2_core_foundation", "CoreFoundation"),
    ("objc2_core_graphics", "CoreGraphics"),
    ("objc2_foundation", "Foundation"),
    ("objc2_metal", "Metal"),
    ("objc2_quartz_core", "QuartzCore"),
    ("", "AudioToolbox"),
    ("", "Carbon"),
    ("", "ColorSync"),
    ("", "CoreAudio"),
    ("", "Security"),
    ("", "UniformTypeIdentifiers"),
];

/// The folders of libSystem's headers (`usr/include`), whose functions
/// the crates declare themselves, with no framework to link.
const LIBSYSTEM: &[&str] = &["dispatch", "mach", "malloc", "os", "pthread", "sys"];

#[test]
fn no_crate_calls_what_the_oldest_macos_lacks() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("the workspace");
    let floor = floor(&read(&root.join(".cargo/config.toml")));
    let sdk = sdk();
    let mut api = Api::default();
    let frameworks = sdk.join("System/Library/Frameworks");
    let mut read_all = |headers: Vec<PathBuf>| {
        for header in headers {
            // A few headers hold bytes that are not UTF-8, in comments.
            let bytes = std::fs::read(&header).expect("a header");
            api.read(&String::from_utf8_lossy(&bytes));
        }
    };
    for (_, framework) in FRAMEWORKS {
        read_all(headers(&frameworks.join(format!("{framework}.framework"))));
    }
    for folder in LIBSYSTEM {
        read_all(files(&sdk.join("usr/include").join(folder), "h"));
    }

    let mut unread = BTreeSet::new();
    let mut found = BTreeSet::new();
    for path in sources(&root.join("crates")) {
        let source = without_comments(&read(&path));
        unread.extend(frameworks_of(&source));
        let file = path.strip_prefix(root).expect("in the workspace");
        for (name, since) in api.newer(&source, floor) {
            found.insert((file.display().to_string(), name, since));
        }
    }
    for (_, framework) in FRAMEWORKS {
        unread.remove(*framework);
    }
    assert!(unread.is_empty(), "add to FRAMEWORKS: {unread:?}");

    let settings = read(&sdk.join("SDKSettings.json"));
    let newest = (settings.split_once("\"Version\":\""))
        .and_then(|(_, rest)| version(rest))
        .expect("the SDK's version");
    for (file, name, since, _) in ASKED_FIRST {
        let before = found.len();
        found.retain(|(in_file, called, _)| !(in_file == file && called == name));
        // An older SDK does not know the name at all.
        assert!(
            found.len() < before || newest < *since,
            "{file} no longer calls {name}, which the SDK {}.{} says came in macOS {}.{}: \
             drop its row from ASKED_FIRST",
            newest.0,
            newest.1,
            since.0,
            since.1
        );
    }
    for (file, name, _) in KUI_NAMES {
        let before = found.len();
        found.retain(|(in_file, called, _)| !(in_file == file && called == name));
        assert!(
            found.len() < before,
            "{file} no longer has a {name} the SDK {}.{} reads as newer: drop its row from \
             KUI_NAMES",
            newest.0,
            newest.1
        );
    }
    let lines: Vec<String> = found
        .iter()
        .map(|(file, name, (major, minor))| format!("{file}: {name} (macOS {major}.{minor})"))
        .collect();
    assert!(
        lines.is_empty(),
        "newer than macOS {}.{}, KUI's floor, says the SDK {}.{} in {}: use what was there \
         before, or ask with respondsToSelector: and add a row to ASKED_FIRST (a name of KUI's \
         own: a row to KUI_NAMES):\n{}",
        floor.0,
        floor.1,
        newest.0,
        newest.1,
        sdk.display(),
        lines.join("\n")
    );
}

/// The reading of the headers and of the source, on planted ones: each
/// form a call takes is found, and what is as old as the floor is not.
#[test]
fn a_planted_call_is_found() {
    let mut api = Api::default();
    api.read(
        "/* - (void)inAComment API_AVAILABLE(macos(15.0)); */\n\
         #define EXPORT extern\n\
         extern \"C\"\n\
         {\n\
         NS_ASSUME_NONNULL_BEGIN\n\
         @class NSNewThing;\n\
         @interface NSScreen : NSObject\n\
         @property (readonly) CGDirectDisplayID CGDirectDisplayID API_AVAILABLE(macos(26.0)) NS_REFINED;\n\
         @property (copy, getter=isLoud) NSString *loud API_AVAILABLE(macos(15.0), ios(18.0));\n\
         - (void)show:(NSInteger (^)(id))how over:(id)other API_AVAILABLE(ios(18.0), macos(15.4));\n\
         - (void)hide;\n\
         @property NSInteger rank API_AVAILABLE(macos(15.0));\n\
         @property NSInteger depth API_DEPRECATED(\"no\", macos(10.0, 15.0));\n\
         @end\n\
         API_AVAILABLE(macos(15.0))\n\
         @interface NSNewThing : NSObject\n\
         - (void)begin;\n\
         @end\n\
         @interface NSOldThing : NSScreen { NSInteger _count; }\n\
         - (NSInteger)rank;\n\
         @end\n\
         @interface NSScreen (NSMore)\n\
         - (void)wait NS_SWIFT_NAME(wait()) API_AVAILABLE(macos(15.0));\n\
         @end\n\
         API_AVAILABLE(macos(15.0))\n\
         @protocol NSNewProtocol <NSObject>\n\
         @end\n\
         typedef NS_ENUM(NSInteger, NSKind) {\n\
             NSKindOne, NSKindTwo API_AVAILABLE(macos(15.0)) = 4, NSKindThree\n\
         };\n\
         CF_EXPORT CFTypeRef CFNewCall(CFIndex at) API_AVAILABLE(macos(15.0));\n\
         CF_EXPORT const CFStringRef kCFNewKey API_AVAILABLE(macos(15.0));\n\
         CF_EXPORT CFTypeRef CFOldCall(CFIndex at) API_AVAILABLE(macos(14.0));\n\
         CSEXTERN CFStringRef kCSNewKey CS_AVAILABLE_STARTING(15.0, 18.0);\n\
         #define WAIT_AVAILABILITY \\\n\
           API_AVAILABLE(macos(14.4))\n\
         WAIT_AVAILABILITY OS_EXPORT int\n\
         os_new_wait(void *at);\n\
         API_AVAILABLE_BEGIN(macos(15.0))\n\
         CF_EXPORT void CFPartFirst(void);\n\
         CF_EXPORT void CFPartNext(void);\n\
         API_AVAILABLE_END\n\
         CF_EXPORT void CFAfterPart(void);\n\
         }\n",
    );
    let found = |source: &str| -> Vec<String> {
        api.newer(&without_comments(source), (14, 0))
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    };
    for (source, name) in [
        (
            "NSScreen::screens(); let id = screen.CGDirectDisplayID();",
            "CGDirectDisplayID",
        ),
        ("NSScreen::CGDirectDisplayID(&screen)", "CGDirectDisplayID"),
        ("map(NSScreen::CGDirectDisplayID)", "CGDirectDisplayID"),
        // What a class inherits.
        ("NSOldThing; a.CGDirectDisplayID()", "CGDirectDisplayID"),
        ("NSScreen; thing.isLoud()", "isLoud"),
        // A camel-case name on an object whose class the file never names.
        (
            "let screen = w.screen(); screen.CGDirectDisplayID()",
            "CGDirectDisplayID",
        ),
        ("label.isLoud()", "isLoud"),
        // A path with the class's arguments.
        ("NSScreen::<A, B>::rank(&s)", "rank"),
        // Two of the file's classes: the newest of theirs, on either.
        ("NSOldThing; NSScreen; thing.rank()", "rank"),
        ("NSScreen; thing.setLoud(None)", "setLoud"),
        ("NSScreen; thing.r#wait()", "wait"),
        ("NSScreen; thing.show_over(&block, &other)", "show_over"),
        ("msg_send![&*thing, show: how, over: other]", "show_over"),
        ("msg_send![thing, isLoud]", "isLoud"),
        ("thing.performSelector(sel!(show:over:));", "show_over"),
        ("use objc2_app_kit_03::NSNewThing;", "NSNewThing"),
        ("use objc2_app_kit_03::NSNewProtocol;", "NSNewProtocol"),
        ("fn CFNewCall(at: isize) -> *const c_void;", "CFNewCall"),
        ("unsafe { kCFNewKey }", "kCFNewKey"),
        ("unsafe { kCSNewKey }", "kCSNewKey"),
        ("fn os_new_wait(at: *mut c_void) -> i32;", "os_new_wait"),
        ("fn CFPartFirst();", "CFPartFirst"),
        ("fn CFPartNext();", "CFPartNext"),
    ] {
        assert_eq!(found(source), [name], "{source}");
    }
    assert_eq!(found("NSNewThing; x.begin()"), ["NSNewThing", "begin"]);
    for source in [
        "NSScreen; let id: objc2_core_graphics_03::CGDirectDisplayID;",
        "// screen.CGDirectDisplayID()",
        // KUI's own methods, of the same names in snake case and plain.
        "label.is_loud(); other.begin();",
        // A class's own declaration, older than what it inherits.
        "NSOldThing::rank(&thing)",
        "NSOldThing; thing.hide(); thing.rank(); thing.depth(); thing.inAComment();",
        "CFOldCall(0); CFAfterPart(); NSKind::NSKindOne; NSKindTwo; NSOldThing; NSScreen",
        "let begin = 1; begin + show_over",
    ] {
        assert_eq!(found(source), [""; 0], "{source}");
    }
    assert_eq!(
        floor("[env]\nMACOSX_DEPLOYMENT_TARGET = { value = \"14.2\" }\n"),
        (14, 2)
    );
    assert_eq!(
        frameworks_of("use objc2_web_kit_03::X;\n#[link(name = \"IOKit\", kind = \"framework\")]"),
        BTreeSet::from(["IOKit".to_owned(), "objc2_web_kit".to_owned()])
    );
}

/// What the headers declare, with the version each came in (`(0, 0)` when
/// they say none), the oldest of every declaration of it.
#[derive(Default)]
struct Api {
    /// Methods and properties, named as objc2 names them, by the class or
    /// protocol that declares them.
    members: BTreeMap<String, BTreeMap<String, Version>>,
    /// Classes, protocols, functions and constants.
    globals: BTreeMap<String, Version>,
    /// The superclass and the protocols of each class and protocol.
    parents: BTreeMap<String, BTreeSet<String>>,
}

impl Api {
    /// Reads one header.
    fn read(&mut self, header: &str) {
        let versions = named_versions(header);
        // The class being read and its own version, and the version of the
        // part between `API_AVAILABLE_BEGIN(…)` and `API_AVAILABLE_END`, for
        // a declaration that says none.
        let mut class = (String::new(), (0, 0));
        let mut part = (0, 0);
        for statement in statements(header) {
            if statement.contains("API_AVAILABLE_END") {
                part = (0, 0);
            }
            if let Some((_, rest)) = statement.split_once("API_AVAILABLE_BEGIN") {
                part = since(&rest[..closing(rest)]).unwrap_or_default();
            }
            let since = since(&statement)
                .or_else(|| identifiers(&statement).find_map(|word| versions.get(word).copied()))
                .unwrap_or(part.max(class.1));
            if statement == "@end" {
                class = (String::new(), (0, 0));
            } else if let Some(at) = statement.find("@property") {
                let (getter, setter) = property(&statement[at + "@property".len()..]);
                for name in getter.into_iter().chain(setter) {
                    self.member(&class.0, name, since);
                }
            } else if let Some(at) =
                (statement.find("@interface")).or_else(|| statement.find("@protocol"))
            {
                let declared = &statement[at + "@interface".len()..];
                let mut names = identifiers(declared).map(str::to_owned);
                let Some(name) = names.next() else { continue };
                // A category adds to a class, and a bare `@protocol P` only
                // names one: neither declares it.
                let category = declared.contains('(') && !declared.contains(':');
                let bare = !declared.contains([':', '<']);
                if !(category || (bare && since == (0, 0))) {
                    older(&mut self.globals, name.clone(), since);
                }
                let parents = self.parents.entry(name.clone()).or_default();
                if !bare {
                    parents.extend(names);
                }
                class = (name, since);
            } else if statement.starts_with(['-', '+']) {
                self.member(&class.0, method(&statement[1..]), since);
            } else if !statement.starts_with('@')
                && let Some(name) = global(&statement)
            {
                older(&mut self.globals, name, since);
            }
        }
    }

    fn member(&mut self, class: &str, name: String, since: Version) {
        let names = self.members.entry(class.to_owned()).or_default();
        older(names, name, since);
    }

    /// The version `name` has on `class`: that of its nearest declaration,
    /// the class's own or what it inherits (superclass and protocols, the
    /// newest of those at one remove).
    fn on_class(&self, class: &str, name: &str) -> Option<Version> {
        let mut seen = BTreeSet::new();
        let mut level = vec![class];
        while !level.is_empty() {
            let found = (level.iter())
                .filter_map(|class| self.members.get(*class)?.get(name).copied())
                .max();
            if found.is_some() {
                return found;
            }
            seen.extend(level.iter().copied());
            level = (level.iter())
                .flat_map(|class| self.parents.get(*class).into_iter().flatten())
                .map(String::as_str)
                .filter(|parent| !seen.contains(parent))
                .collect();
        }
        None
    }

    /// The oldest version any class or protocol declares `name` at.
    fn in_any_class(&self, name: &str) -> Option<Version> {
        (self.members.values())
            .filter_map(|names| names.get(name).copied())
            .min()
    }

    /// The names `source` (without comments) calls or uses that came after
    /// `floor`, in order.
    fn newer(&self, source: &str, floor: Version) -> Vec<(String, Version)> {
        // The classes the file names.
        let classes: BTreeSet<&str> = identifiers(source)
            .filter(|word| self.parents.contains_key(*word))
            .collect();
        // On any of them, the newest; a camel-case name none has, in any
        // class.
        let called = |name: &str| {
            (classes.iter())
                .filter_map(|class| self.on_class(class, name))
                .max()
                .or_else(|| {
                    let camel = name.bytes().skip(1).any(|b| b.is_ascii_uppercase());
                    camel.then(|| self.in_any_class(name)).flatten()
                })
        };

        let mut newer: Vec<(String, Version)> = Vec::new();
        let mut note = |name: &str, since: Option<Version>| {
            if let Some(since) = since
                && since > floor
                && !newer.iter().any(|(known, _)| known == name)
            {
                newer.push((name.to_owned(), since));
            }
        };
        for (at, name) in words(source) {
            let before = source[..at].trim_end();
            let before = before.strip_suffix("r#").unwrap_or(before);
            let called_here = source[at + name.len()..].trim_start().starts_with('(');
            // `NSScreen::screens`, called or passed, but no path to a type.
            let of_a_class = (before.strip_suffix("::"))
                .and_then(class_of_path)
                .filter(|class| classes.contains(class));
            if let Some(class) = of_a_class {
                note(name, self.on_class(class, name));
            } else if called_here && before.ends_with('.') {
                note(name, called(name));
            }
            // A C function in lower case is declared or called as one: the
            // word alone may be a name of KUI's own.
            let in_c = name.bytes().any(|b| b.is_ascii_uppercase())
                || before.ends_with("fn")
                || before.ends_with("libc::");
            if in_c {
                note(name, self.globals.get(name).copied());
            }
        }
        for selector in selectors(source) {
            note(&selector, self.in_any_class(&selector));
        }
        newer
    }
}

/// The class a path ends in, before the `::` of what it names:
/// `objc2_app_kit_03::NSScreen`, `NSDictionary::<K, V>`.
fn class_of_path(path: &str) -> Option<&str> {
    let mut path = path.trim_end();
    if path.ends_with('>') {
        let mut depth = 0_usize;
        let open = path.char_indices().rev().find_map(|(at, c)| {
            match c {
                '>' => depth += 1,
                '<' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(at);
                    }
                }
                _ => {}
            }
            None
        })?;
        path = path[..open].trim_end();
        path = path.strip_suffix("::").unwrap_or(path);
    }
    path.rsplit(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
}

/// Keeps the oldest version `name` is declared at.
fn older(names: &mut BTreeMap<String, Version>, name: String, since: Version) {
    names
        .entry(name)
        .and_modify(|known| *known = since.min(*known))
        .or_insert(since);
}

/// `text` with each comment replaced by a space (C's and Rust's are
/// written alike; one in a string literal is taken for a comment too).
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('/') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            rest.find("*/").map_or(rest.len(), |end| end + 2)
        } else {
            out.push('/');
            rest = &rest[1..];
            continue;
        };
        out.push(' ');
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// A header's declarations, each on its own: without comments, the
/// preprocessor's lines and what is in braces (an enum's cases, a struct's
/// fields, an inline function's body).
fn statements(header: &str) -> Vec<String> {
    let text = without_comments(header);
    let mut code = String::with_capacity(text.len());
    let mut continued = false;
    for line in text.lines() {
        let directive = continued || line.trim_start().starts_with('#');
        continued = directive && line.trim_end().ends_with('\\');
        if directive {
            continue;
        }
        // A class's first line ends without a semicolon, and so do the
        // `@end`, `@optional` and `@required` lines.
        let start = line.trim_start();
        let alone = ["@end", "@optional", "@required"]
            .iter()
            .any(|word| start.starts_with(word));
        if alone || start.starts_with("@property") || start.starts_with(['-', '+']) {
            code.push(';');
        }
        code.push_str(line);
        code.push(if alone { ';' } else { '\n' });
    }
    let code = without_extern_c(&code);
    let mut statements = Vec::new();
    let mut depth = 0_usize;
    let mut start = 0;
    for (at, byte) in code.bytes().enumerate() {
        match byte {
            b'{' | b';' | b'}' => {
                let statement = code[start..at].trim();
                if depth == 0 && !statement.is_empty() {
                    statements.push(statement.to_owned());
                }
                start = at + 1;
                match byte {
                    b'{' => depth += 1,
                    b'}' => depth = depth.saturating_sub(1),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    statements
}

/// The availability a header gives a name to, for its own declarations:
/// `#define OS_WAIT_ON_ADDR_AVAILABILITY __API_AVAILABLE(macos(14.4))`.
fn named_versions(header: &str) -> BTreeMap<String, Version> {
    let lines = without_comments(header).replace("\\\n", " ");
    (lines.lines())
        .filter_map(|line| line.trim_start().strip_prefix("#define"))
        .filter_map(|line| Some((identifiers(line).next()?.to_owned(), since(line)?)))
        .collect()
}

/// `code` without the braces' start of each `extern "C" {`: what is inside
/// is the header's own level.
fn without_extern_c(code: &str) -> String {
    const EXTERN_C: &str = "extern \"C\"";
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(at) = rest.find(EXTERN_C) {
        out.push_str(&rest[..at]);
        rest = &rest[at + EXTERN_C.len()..];
        rest = rest.trim_start().strip_prefix('{').unwrap_or(rest);
    }
    out.push_str(rest);
    out
}

/// The macOS version a declaration says it came in: the first in its
/// `macos(…)`, which is also the one a deprecated name came in
/// (ColorSync's `CS_AVAILABLE_STARTING(…)` has it first, too).
fn since(statement: &str) -> Option<Version> {
    let at = ["macos(", "macosx(", "AVAILABLE_STARTING("]
        .iter()
        .filter_map(|word| Some(statement.find(word)? + word.len()))
        .min()?;
    version(&statement[at..])
}

/// `15.0`, `10_7` or `15` at the start of `text`.
fn version(text: &str) -> Option<Version> {
    let number = |text: &str| -> Option<(u32, usize)> {
        let digits = text.bytes().take_while(u8::is_ascii_digit).count();
        Some((text[..digits].parse().ok()?, digits))
    };
    let text = text.trim_start();
    let (major, digits) = number(text)?;
    let minor = text[digits..]
        .strip_prefix(['.', '_'])
        .and_then(number)
        .map_or(0, |(minor, _)| minor);
    Some((major, minor))
}

/// The declaration without the macros after it (`API_AVAILABLE(…)`,
/// `NS_SWIFT_NAME(…)`), and without those before it.
fn without_macros(declaration: &str) -> &str {
    let is_macro = |word: &str| {
        word.contains('_')
            && word.len() > 3
            && word
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    };
    let mut rest = declaration.trim_start();
    while let Some(word) = identifiers(rest)
        .next()
        .filter(|w| rest.starts_with(w) && is_macro(w))
    {
        rest = rest[word.len()..].trim_start();
        if rest.starts_with('(') {
            rest = rest[closing(rest)..].trim_start();
        }
    }
    let end = words(rest)
        .find(|(_, word)| is_macro(word))
        .map_or(rest.len(), |(at, _)| at);
    rest[..end].trim_end()
}

/// Past the parenthesis or bracket that closes the one `text` starts with.
fn closing(text: &str) -> usize {
    let mut depth = 0_usize;
    for (at, byte) in text.bytes().enumerate() {
        match byte {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return at + 1;
                }
            }
            _ => {}
        }
    }
    text.len()
}

/// A property's getter and setter, from what follows `@property`.
fn property(declared: &str) -> (Option<String>, Option<String>) {
    let declared = declared.trim_start();
    let (attributes, rest) = if declared.starts_with('(') {
        declared.split_at(closing(declared))
    } else {
        ("", declared)
    };
    let rest = without_macros(rest);
    // A block's name is inside its type: `void (^handler)(id)`.
    let name = match rest.find("(^") {
        Some(at) => identifiers(&rest[at..]).next(),
        None => identifiers(rest).last(),
    };
    let Some(name) = name else {
        return (None, None);
    };
    let getter = attributes
        .split_once("getter")
        .and_then(|(_, rest)| identifiers(rest).next())
        .unwrap_or(name);
    let setter = (!attributes.contains("readonly")).then(|| {
        let (first, rest) = name.split_at(1);
        format!("set{}{rest}", first.to_uppercase())
    });
    (Some(getter.to_owned()), setter)
}

/// A method as objc2 names it, from what follows its `-` or `+`: the
/// selector's parts joined by underscores.
fn method(declared: &str) -> String {
    // Without the types, which are in parentheses.
    let plain = outside_brackets(declared);
    let plain = without_macros(&plain);
    let parts: Vec<&str> = words(plain)
        .filter(|(at, word)| plain[at + word.len()..].trim_start().starts_with(':'))
        .map(|(_, word)| word)
        .collect();
    if parts.is_empty() {
        identifiers(plain).next().unwrap_or_default().to_owned()
    } else {
        parts.join("_")
    }
}

/// `text` with each bracketed part replaced by a space.
fn outside_brackets(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find(['(', '[', '{']) {
        out.push_str(&rest[..open]);
        out.push(' ');
        rest = &rest[open + closing(&rest[open..])..];
    }
    out.push_str(rest);
    out
}

/// The function or constant a declaration names; `None` for a type's.
fn global(statement: &str) -> Option<String> {
    let declared = without_macros(statement);
    // `@class A, B;` after a macro that stands alone.
    if declared.starts_with("typedef") || declared.starts_with('@') {
        return None;
    }
    let name = match declared.find('(') {
        Some(at) => identifiers(&declared[..at]).last(),
        None => identifiers(declared).last(),
    }?;
    // A word alone, or one that is all lower case, is a part of something
    // else (`struct`, `extern`).
    let named =
        declared.len() > name.len() && name.bytes().any(|b| b.is_ascii_uppercase() || b == b'_');
    named.then(|| name.to_owned())
}

/// Each selector written out in Rust source, as objc2 names its method:
/// `sel!(a:b:)`, and the keywords of a `msg_send![receiver, a: x, b: y]`.
fn selectors(source: &str) -> Vec<String> {
    let mut selectors = Vec::new();
    for (at, _) in source.match_indices("sel!(") {
        let inner = &source[at + "sel!".len()..];
        let inner = &inner[1..closing(inner) - 1];
        selectors.push(identifiers(inner).collect::<Vec<_>>().join("_"));
    }
    for (at, _) in source.match_indices("msg_send![") {
        let inner = &source[at + "msg_send!".len()..];
        let inner = &inner[1..closing(inner) - 1];
        let flat = outside_brackets(inner);
        let Some((_, message)) = flat.split_once(',') else {
            continue;
        };
        let keywords: Vec<&str> = words(message)
            .filter(|(at, word)| {
                let after = &message[at + word.len()..];
                after.starts_with(':')
                    && !after.starts_with("::")
                    && !message[..*at].ends_with("::")
            })
            .map(|(_, word)| word)
            .collect();
        if keywords.is_empty() {
            selectors.extend(identifiers(message).next().map(str::to_owned));
        } else {
            selectors.push(keywords.join("_"));
        }
    }
    selectors
}

/// Each identifier in `text`, with where it starts.
fn words(text: &str) -> impl Iterator<Item = (usize, &str)> {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let bytes = text.as_bytes();
    let mut at = 0;
    std::iter::from_fn(move || {
        while at < bytes.len() && !is_word(bytes[at]) {
            at += 1;
        }
        let start = at;
        while at < bytes.len() && is_word(bytes[at]) {
            at += 1;
        }
        (start < at).then(|| (start, &text[start..at]))
    })
}

fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    words(text)
        .map(|(_, word)| word)
        .filter(|word| !word.starts_with(|c: char| c.is_ascii_digit()))
}

/// The frameworks a source file uses: an objc2 package's binding (by the
/// framework when it is listed, else by the package), or one linked by
/// hand.
fn frameworks_of(source: &str) -> BTreeSet<String> {
    let mut used = BTreeSet::new();
    for (_, word) in words(source) {
        // `objc2_app_kit_03`, as the workspace renames them.
        if let Some((package, number)) = word.rsplit_once('_')
            && package.starts_with("objc2_")
            && number.bytes().all(|b| b.is_ascii_digit())
        {
            let listed = FRAMEWORKS.iter().find(|(name, _)| *name == package);
            used.insert(
                listed
                    .map_or(package, |(_, framework)| framework)
                    .to_owned(),
            );
        }
    }
    for (at, _) in source.match_indices("#[link(") {
        let attribute = &source[at + "#[link".len()..];
        let attribute = &attribute[..closing(attribute)];
        if attribute.contains("\"framework\"")
            && let Some((_, name)) = attribute.split_once("name")
            && let Some(name) = name.split('"').nth(1)
        {
            used.insert(name.to_owned());
        }
    }
    used
}

/// The deployment target the workspace builds for.
fn floor(config: &str) -> Version {
    let (_, value) = config
        .split_once("\nMACOSX_DEPLOYMENT_TARGET")
        .expect("the deployment target in .cargo/config.toml");
    let value = value.split('"').nth(1).expect("its value");
    version(value).expect("a version")
}

/// The macOS SDK the linker uses.
fn sdk() -> PathBuf {
    if let Some(root) = std::env::var_os("SDKROOT") {
        return root.into();
    }
    let output = Command::new("xcrun")
        .args(["--sdk", "macosx", "--show-sdk-path"])
        .output()
        .expect("xcrun runs");
    assert!(output.status.success(), "no macOS SDK: {output:?}");
    PathBuf::from(String::from_utf8(output.stdout).expect("a path").trim())
}

/// A framework's headers, and those of the frameworks inside it.
fn headers(framework: &Path) -> Vec<PathBuf> {
    let mut found = files(&framework.join("Headers"), "h");
    assert!(!found.is_empty(), "no headers in {}", framework.display());
    if let Ok(inner) = std::fs::read_dir(framework.join("Frameworks")) {
        for entry in inner {
            let inner = entry.expect("a directory entry").path();
            found.extend(files(&inner.join("Headers"), "h"));
        }
    }
    found
}

/// Every crate's source and examples.
fn sources(crates: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(crates).expect("the crates") {
        let krate = entry.expect("a directory entry").path();
        found.extend(files(&krate.join("src"), "rs"));
        found.extend(files(&krate.join("examples"), "rs"));
    }
    assert!(!found.is_empty(), "no sources in {}", crates.display());
    found
}

/// The files under `dir` with this extension; none when it is not there.
fn files(dir: &Path, extension: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return found;
    };
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            found.extend(files(&path, extension));
        } else if path.extension().is_some_and(|ext| ext == extension) {
            found.push(path);
        }
    }
    found
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}
