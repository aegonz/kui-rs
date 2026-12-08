// CoreText reference pictures for KUI's text (design note 1.13b §4.4).
//
// A dev tool outside the cargo graph. It draws a fixed matrix of text lines
// through an opaque, layer-backed AppKit view (TextKit 1: NSLayoutManager,
// which draws decorations too) into sRGB bitmaps at backing scale 1 and 2,
// with the context's font smoothing as AppKit leaves it ("on") and turned
// off ("off"). No system setting changes. It writes PNGs and
// `reference.json`: the rows, the pictures, the conditions they were drawn
// under, and readings taken from the pictures (decoration rows and
// thickness, stroke order, skip-ink, emoji boxes and colours).
// `crates/kui-app/tests/text_reference.rs` draws the same rows through KUI
// and compares optical weight.
//
// Faces: the gated ones are loaded from the files KUI bundles
// (`crates/kui-text/fonts/`), never by family name. The advisory ones are
// the system UI font (as an app gets it, with CoreText's optical size and
// tracking), JetBrains Mono when its plain build is installed, and, in the
// second drawing and the fit only, Verdana and Futura Medium from the
// system's supplemental fonts.
//
// Decorations are not snapped as this bitmap snaps them. A window draws
// TextKit's underline and strikethrough on the point grid at any backing
// scale (the 2x window picture is the 1x one doubled), while a bitmap
// context snaps them to its own device pixels. So the native decoration
// geometry is read, scale-free, from a PDF of the view (`readings.
// decoration_geometry`): TextKit strokes each underline piece and each
// strikethrough as one segment, and the PDF keeps its centre, width and
// ends in points. The 1x bitmap must agree with it row by row (the tool
// fails otherwise); the 2x readings in `readings.decorations` are marked
// non-native. The second drawing (`second_drawing`) holds the rows the
// decoration and emoji PRs fit to; `render fit` sweeps sizes, faces and
// baseline phases for the decoration rule (`fit.json`, `FIT.md`). Both files
// record the same conditions, the tool's last commit among them; draw them
// together, from a committed tool.
//
// From the repository root (no window opens, nothing prompts):
//   mkdir -p target/coretext-ref
//   swiftc -O -swift-version 5 -o target/coretext-ref/render \
//     crates/kui-app/tools/coretext-ref/render.swift
//   target/coretext-ref/render render --repo . --out crates/kui-app/tests/data/coretext \
//     [--window-validation "<the validation's result>"]   # recorded; default "not run"
//   target/coretext-ref/render fit --repo . --out crates/kui-app/tests/data/coretext \
//     [--window-validation "<the validation's result>"] \
//     [--phase-sweep]   # 13-32 pt in 64ths of a point, into fit-phases.json (not kept)
//   target/coretext-ref/render preflight   # may this process capture its window?
//
// The one-time validation (design note 1.13b §4.4) opens one opaque,
// borderless sRGB window per screen and polarity, captures it with
// ScreenCaptureKit and compares the optical weight of each gated text row
// and each row decorated in the ink with the native offscreen picture at
// that screen's scale (the bitmap at 1x; at 2x the PDF of the view
// rasterized, whose decorations sit on the point grid as a window's do).
// It passes when every row is within 1 %, both scales were
// read (a 1x reading needs a 1x screen connected) and no capture's
// background moved; then re-draw the reference with its result in
// `--window-validation`.
// It refuses to open a window when the launching app lacks Screen Recording,
// unless `--request-access` is given, which shows the system prompt once.
// ScreenCaptureKit may still show its own confirmation with access granted,
// so run it with someone at the screen.
//   target/coretext-ref/render validate --repo . --out <dir> [--request-access]

import AppKit
import CoreText
import ScreenCaptureKit

// MARK: The matrix

struct Polarity {
    let id: String
    let fg: UInt32
    let bg: UInt32
}

let polarities = [
    Polarity(id: "dark", fg: 0xE6E8EC, bg: 0x0D1117),
    Polarity(id: "light", fg: 0x111318, bg: 0xFFFFFF),
]
let sizes: [CGFloat] = [10, 11, 12, 13, 16]
let scales = [1, 2]
let arms = ["on", "off"]
/// The stroke colour of the stroke-order row: neither polarity's ink.
let accent: UInt32 = 0xFF3B30
let canvasWidth: CGFloat = 460
let penX: CGFloat = 12
let textLine = "Sphinx of black quartz, judge my vow. 1,234.56"
let decoLine = "Ag gy fjord quay 1,234.56"
let emojiLine = "a\u{1F600}b \u{1F44D}\u{1F3FD} \u{1F1FA}\u{1F1F8} \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{2764}\u{FE0F}"
/// Does a colour glyph cut the underline, and as a box?
let underlineEmojiLine = "a\u{1F600}gy"
/// The marked row's first clause (selected) is this many UTF-16 units.
let markedClause = 5

enum Source {
    /// A font file: repository-relative, or absolute.
    case file(String)
    /// The system UI font, as `NSFont.systemFont(ofSize:)` gives it.
    case system
}

struct Face {
    let id: String
    let gated: Bool
    let source: Source
    /// The file KUI's side loads (repository-relative, or absolute).
    let kuiFile: String
    /// The face's PostScript name, for a file holding several faces.
    var postscript: String? = nil
}

/// Recorded in the `~/` form, never expanded: the reference is exported,
/// so no recorded path names the user (`path` expands it from `HOME`).
let jetbrainsCandidates = [
    "~/Library/Fonts/JetBrainsMono-Regular.ttf",
    "/Library/Fonts/JetBrainsMono-Regular.ttf",
]

func faces() -> (available: [Face], missing: [String]) {
    var available = [
        Face(id: "plex", gated: true, source: .file("crates/kui-text/fonts/IBMPlexSans-Regular.ttf"),
             kuiFile: "crates/kui-text/fonts/IBMPlexSans-Regular.ttf"),
        Face(id: "tuffy", gated: true, source: .file("crates/kui-text/fonts/Tuffy.ttf"),
             kuiFile: "crates/kui-text/fonts/Tuffy.ttf"),
    ]
    var missing: [String] = []
    let sfns = "/System/Library/Fonts/SFNS.ttf"
    if FileManager.default.fileExists(atPath: sfns) {
        available.append(Face(id: "sfns", gated: false, source: .system, kuiFile: sfns))
    } else {
        missing.append("sfns")
    }
    if let path = jetbrainsCandidates.first(where: { FileManager.default.fileExists(atPath: path($0).path) }) {
        available.append(Face(id: "jbmono", gated: false, source: .file(path), kuiFile: path))
    } else {
        missing.append("jbmono")
    }
    return (available, missing)
}

/// The second drawing's and the fit's advisory faces: x-heights and
/// strikeout metrics other than the bundled faces'.
func supplementalFaces() -> (available: [Face], missing: [String]) {
    var available: [Face] = []
    var missing: [String] = []
    for (id, file, name) in [("verdana", "Verdana.ttf", "Verdana"), ("futura", "Futura.ttc", "Futura-Medium")] {
        let path = "/System/Library/Fonts/Supplemental/" + file
        if FileManager.default.fileExists(atPath: path) {
            available.append(Face(id: id, gated: false, source: .file(path), kuiFile: path, postscript: name))
        } else {
            missing.append(id)
        }
    }
    return (available, missing)
}

enum Kind: String {
    /// Plain text in the polarity's ink.
    case text
    /// Underlined and struck through, in the ink.
    case decorated
    /// The same at half the ink's opacity (a dimmed, settled amount).
    case translucent
    /// Ink text with accent-coloured strokes: which draws on top.
    case decoAccent = "deco_accent"
    /// An emoji line in the gated face, falling back to Apple Color Emoji.
    case emoji
    /// Underlined only, in the ink, with a colour glyph inside.
    case underlineEmoji = "underline_emoji"
    /// An input method's marked text, as its clause attributes ask for it:
    /// the first clause (selected) underlined thick, the rest single. An
    /// NSTextView draws marked text's decorations only in a window (offscreen
    /// it keeps no underline attribute and its PDF holds no stroke), so this
    /// is NSLayoutManager drawing those attributes.
    case marked

    /// Whether the row draws an underline, and a strikethrough.
    var strokes: (underline: Bool, strike: Bool) {
        switch self {
        case .decorated, .translucent, .decoAccent: return (true, true)
        case .underlineEmoji, .marked: return (true, false)
        case .text, .emoji: return (false, false)
        }
    }

    /// Whether the row's line reaches emoji height.
    var tall: Bool { self == .emoji || self == .underlineEmoji }
}

struct Row {
    let id: String
    let face: Face
    let kind: Kind
    let size: CGFloat
    let text: String
    let baseline: CGFloat
    /// Left, top, right, bottom, in points from the canvas's top-left.
    let box: [CGFloat]
}

/// Rows stacked down a canvas `width` points wide, each boxed with room
/// for its ink. `phase` moves a row's baseline off the point grid.
struct Stack {
    let width: CGFloat
    var rows: [Row] = []
    var y: CGFloat = 4

    mutating func add(_ id: String, _ face: Face, _ kind: Kind, _ size: CGFloat, _ text: String,
                      phase: CGFloat = 0)
    {
        let above = ceil(size * (kind.tall ? 1.3 : 1.05)) + 3
        let below = ceil(size * (kind.tall ? 0.5 : 0.4)) + 3
        let baseline = y + above
        rows.append(Row(id: id, face: face, kind: kind, size: size, text: text, baseline: baseline + phase,
                        box: [4, y, width - 4, baseline + below]))
        y = baseline + below + 4
    }
}

func layoutRows(_ faces: [Face]) -> (rows: [Row], height: CGFloat) {
    var stack = Stack(width: canvasWidth)
    for face in faces {
        for size in sizes {
            stack.add("\(face.id)-\(Int(size))", face, .text, size, textLine)
        }
    }
    let plex = faces[0]
    let tuffy = faces[1]
    // Two sizes per face, so a stroke rule (the font's tables, or a share of
    // the x-height) can be told apart from the rows it lands on.
    stack.add("plex-13-decorated", plex, .decorated, 13, decoLine)
    stack.add("tuffy-13-decorated", tuffy, .decorated, 13, decoLine)
    stack.add("plex-16-decorated", plex, .decorated, 16, decoLine)
    stack.add("tuffy-16-decorated", tuffy, .decorated, 16, decoLine)
    stack.add("plex-13-translucent", plex, .translucent, 13, decoLine)
    stack.add("plex-13-deco-accent", plex, .decoAccent, 13, decoLine)
    stack.add("plex-13-emoji", plex, .emoji, 13, emojiLine)
    return (stack.rows, stack.y)
}

/// The second drawing: Apple Color Emoji after Plex text at the sizes the
/// emoji's native size is fitted at besides the first drawing's 13 pt (the
/// emoji font's tracking changes at 16, 22 and 29 pt), decorated rows at
/// larger sizes in the bundled faces and in two advisory faces, an
/// underlined colour glyph, and an input method's marked text. The canvas
/// is as wide as its widest line.
func secondRows(_ faces: [Face], _ supplemental: [Face]) -> (rows: [Row], width: CGFloat, height: CGFloat) {
    let plex = faces[0]
    let tuffy = faces[1]
    var plan: [(String, Face, Kind, CGFloat, String)] = []
    for size: CGFloat in [9, 11, 16, 20, 24, 32, 48] {
        plan.append(("plex-\(Int(size))-emoji", plex, .emoji, size, emojiLine))
    }
    for size: CGFloat in [20, 32, 48] {
        for face in [plex, tuffy] {
            plan.append(("\(face.id)-\(Int(size))-decorated", face, .decorated, size, decoLine))
        }
    }
    for face in supplemental {
        for size: CGFloat in [13, 20, 32] {
            plan.append(("\(face.id)-\(Int(size))-decorated", face, .decorated, size, decoLine))
        }
    }
    for size: CGFloat in [16, 32] {
        plan.append(("plex-\(Int(size))-underline-emoji", plex, .underlineEmoji, size, underlineEmojiLine))
    }
    plan.append(("plex-20-marked", plex, .marked, 20, decoLine))
    let widest = plan.map { NSAttributedString(string: $0.4, attributes: [.font: font($0.1, $0.3)]).size().width }
        .max() ?? 0
    var stack = Stack(width: ceil((widest + penX + 12) / 10) * 10)
    for (id, face, kind, size, text) in plan { stack.add(id, face, kind, size, text) }
    return (stack.rows, stack.width, stack.y)
}

// MARK: Fonts

var repoRoot = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)

/// The home directory a recorded `~/` path is under: `HOME`, as the Rust
/// side expands it.
let home = URL(fileURLWithPath: ProcessInfo.processInfo.environment["HOME"] ?? NSHomeDirectory())

func fail(_ message: String) -> Never {
    FileHandle.standardError.write("render.swift: \(message)\n".data(using: .utf8)!)
    exit(1)
}

/// A face file's URL: repository-relative, absolute, or `~/` under `home`.
func path(_ file: String) -> URL {
    if file.hasPrefix("~/") { return home.appendingPathComponent(String(file.dropFirst(2))) }
    return file.hasPrefix("/") ? URL(fileURLWithPath: file) : repoRoot.appendingPathComponent(file)
}

func font(_ face: Face, _ size: CGFloat) -> NSFont {
    switch face.source {
    case .system:
        return NSFont.systemFont(ofSize: size)
    case .file(let file):
        let url = path(file)
        guard let descriptors = CTFontManagerCreateFontDescriptorsFromURL(url as CFURL) as? [CTFontDescriptor],
              let descriptor = descriptors.first(where: {
                  face.postscript == nil
                      || CTFontDescriptorCopyAttribute($0, kCTFontNameAttribute) as? String == face.postscript
              })
        else { fail("cannot read \(face.postscript ?? "a face") from \(url.path)") }
        return unsafeBitCast(CTFontCreateWithFontDescriptor(descriptor, size, nil), to: NSFont.self)
    }
}

func ctFont(_ font: NSFont) -> CTFont { unsafeBitCast(font, to: CTFont.self) }

func table(_ font: NSFont, _ tag: Int) -> Data? {
    CTFontCopyTable(ctFont(font), CTFontTableTag(tag), []) as Data?
}

func num(_ v: Int?) -> Any { v.map { $0 as Any } ?? NSNull() }

func i16(_ data: Data?, _ at: Int) -> Int? {
    guard let data, data.count >= at + 2 else { return nil }
    let bytes = [UInt8](data[data.startIndex + at ..< data.startIndex + at + 2])
    return Int(Int16(bitPattern: UInt16(bytes[0]) << 8 | UInt16(bytes[1])))
}

/// `url`'s path as recorded: relative to the repository root when it lies
/// under it, else in the `~/` form when it lies under `home` (no recorded
/// path names the user), else as it is.
func recordedPath(_ url: URL) -> String {
    let full = url.resolvingSymlinksInPath().path
    for (dir, prefix) in [(repoRoot, ""), (home, "~/")] {
        let root = dir.resolvingSymlinksInPath().path + "/"
        if full.hasPrefix(root) { return prefix + full.dropFirst(root.count) }
    }
    return full
}

/// What a face's tables say about its decorations, in font units, and the
/// file CoreText drew it from (repository-relative for a bundled face, so
/// the reference does not change with the checkout's path; `~/` for one
/// under the home directory).
func faceFacts(_ face: Face) -> [String: Any] {
    let f = font(face, 13)
    let ct = ctFont(f)
    let url = (CTFontCopyAttribute(ct, kCTFontURLAttribute) as? URL).map(recordedPath) ?? "unknown"
    if face.gated && url != face.kuiFile {
        fail("gated face \(face.id) loaded from \(url), not \(face.kuiFile)")
    }
    let post = table(f, kCTFontTablePost)
    let os2 = table(f, kCTFontTableOS2)
    var facts: [String: Any] = [
        "id": face.id,
        "gated": face.gated,
        "coretext_source": { if case .file = face.source { return "file" } else { return "NSFont.systemFont" } }(),
        "kui_file": face.kuiFile,
        "loaded_from": url,
        "postscript_name": CTFontCopyPostScriptName(ct) as String,
        "units_per_em": Int(CTFontGetUnitsPerEm(ct)),
        "os2_weight_class": num(i16(os2, 4)),
        "post_underline_position": num(i16(post, 8)),
        "post_underline_thickness": num(i16(post, 10)),
        "os2_strikeout_size": num(i16(os2, 26)),
        "os2_strikeout_position": num(i16(os2, 28)),
        "os2_x_height": num(i16(os2, 86)),
    ]
    facts["coretext_underline_position_pt_at_13"] = round4(Double(CTFontGetUnderlinePosition(ct)))
    facts["coretext_underline_thickness_pt_at_13"] = round4(Double(CTFontGetUnderlineThickness(ct)))
    return facts
}

// MARK: Drawing

func color(_ rgb: UInt32, alpha: CGFloat = 1) -> NSColor {
    NSColor(srgbRed: CGFloat((rgb >> 16) & 0xFF) / 255, green: CGFloat((rgb >> 8) & 0xFF) / 255,
            blue: CGFloat(rgb & 0xFF) / 255, alpha: alpha)
}

/// What a picture draws: every row as its kind says, or one part of it
/// for a reading.
enum Variant: Equatable {
    case full
    /// No decorations anywhere.
    case plain
    case underlineOnly
    case strikeOnly
    /// One glyph of one row alone.
    case glyph(row: String, index: Int)
}

/// One row laid out by TextKit 1 at the row's pen and baseline.
final class Line {
    let storage: NSTextStorage
    let manager = NSLayoutManager()
    let origin: NSPoint

    init(_ text: NSAttributedString, pen: CGFloat, baseline: CGFloat) {
        storage = NSTextStorage(attributedString: text)
        let container = NSTextContainer(size: NSSize(width: 100_000, height: 10_000))
        container.lineFragmentPadding = 0
        manager.addTextContainer(container)
        storage.addLayoutManager(manager)
        manager.ensureLayout(for: container)
        let fragment = manager.lineFragmentRect(forGlyphAt: 0, effectiveRange: nil)
        let location = manager.location(forGlyphAt: 0)
        origin = NSPoint(x: pen - fragment.minX, y: baseline - fragment.minY - location.y)
    }

    var glyphCount: Int { manager.numberOfGlyphs }

    /// The pen after the line's last glyph.
    var end: CGFloat { origin.x + manager.lineFragmentUsedRect(forGlyphAt: 0, effectiveRange: nil).maxX }

    /// Whether glyph `index` draws: not the null glyph TextKit gives the
    /// rest of a multi-unit cluster, nor a control character.
    func draws(_ index: Int) -> Bool {
        manager.propertyForGlyph(at: index).isDisjoint(with: [.null, .controlCharacter])
    }

    func draw(_ range: NSRange? = nil) {
        manager.drawGlyphs(forGlyphRange: range ?? NSRange(location: 0, length: glyphCount), at: origin)
    }

    /// Glyph `index`'s pen x, its characters, the font they draw in and
    /// the glyph's id in that font.
    func glyph(_ index: Int) -> Glyph {
        let chars = manager.characterRange(forGlyphRange: NSRange(location: index, length: 1),
                                           actualGlyphRange: nil)
        let font = storage.attribute(.font, at: chars.location, effectiveRange: nil) as! NSFont
        let text = (storage.string as NSString).substring(with: chars)
        let fragment = manager.lineFragmentRect(forGlyphAt: index, effectiveRange: nil)
        return Glyph(pen: origin.x + fragment.minX + manager.location(forGlyphAt: index).x, text: text,
                     font: font, id: manager.cgGlyph(at: index))
    }
}

struct Glyph {
    let pen: CGFloat
    let text: String
    let font: NSFont
    let id: CGGlyph
}

final class MatrixView: NSView {
    let rows: [Row]
    let polarity: Polarity
    var smoothing = "on"
    var variant = Variant.full

    init(rows: [Row], polarity: Polarity, height: CGFloat, width: CGFloat = canvasWidth) {
        self.rows = rows
        self.polarity = polarity
        super.init(frame: NSRect(x: 0, y: 0, width: width, height: height))
        wantsLayer = true
        layer?.isOpaque = true
    }

    required init?(coder: NSCoder) { fatalError("unused") }

    override var isFlipped: Bool { true }
    override var isOpaque: Bool { true }

    func line(_ row: Row) -> Line {
        let opaque = color(polarity.fg)
        var attrs: [NSAttributedString.Key: Any] = [
            .font: font(row.face, row.size),
            .foregroundColor: row.kind == .translucent ? color(polarity.fg, alpha: 0.5) : opaque,
        ]
        if variant != .plain {
            if row.kind.strokes.underline && variant != .strikeOnly {
                attrs[.underlineStyle] = NSUnderlineStyle.single.rawValue
            }
            if row.kind.strokes.strike && variant != .underlineOnly {
                attrs[.strikethroughStyle] = NSUnderlineStyle.single.rawValue
            }
            if row.kind == .decoAccent {
                attrs[.underlineColor] = color(accent)
                attrs[.strikethroughColor] = color(accent)
            }
        }
        let text = NSMutableAttributedString(string: row.text, attributes: attrs)
        if row.kind == .marked && attrs[.underlineStyle] != nil {
            // The clause styles an input method hands over: the selected
            // clause thick, the rest single.
            text.addAttribute(.underlineStyle, value: NSUnderlineStyle.thick.rawValue,
                              range: NSRange(location: 0, length: markedClause))
        }
        return Line(text, pen: penX, baseline: row.baseline)
    }

    override func draw(_ dirtyRect: NSRect) {
        if smoothing == "off" {
            NSGraphicsContext.current?.cgContext.setShouldSmoothFonts(false)
        }
        color(polarity.bg).setFill()
        bounds.fill()
        for row in rows {
            if case let .glyph(id, index) = variant {
                if row.id == id { line(row).draw(NSRange(location: index, length: 1)) }
            } else {
                line(row).draw()
            }
        }
    }
}

let srgb = CGColorSpace(name: CGColorSpace.sRGB)!

/// A picture's pixels: B, G, R, X bytes, rows packed, sRGB-encoded.
struct Pixels {
    let width: Int
    let height: Int
    let bytes: [UInt8]
    let image: CGImage

    init(_ context: CGContext) {
        width = context.width
        height = context.height
        let data = context.data!.assumingMemoryBound(to: UInt8.self)
        var packed = [UInt8](repeating: 0, count: width * height * 4)
        for y in 0 ..< height {
            for x in 0 ..< width * 4 { packed[y * width * 4 + x] = data[y * context.bytesPerRow + x] }
        }
        bytes = packed
        image = context.makeImage()!
    }

    func rgb(_ x: Int, _ y: Int) -> (UInt8, UInt8, UInt8) {
        let i = (y * width + x) * 4
        return (bytes[i + 2], bytes[i + 1], bytes[i])
    }
}

func bitmap(_ width: Int, _ height: Int) -> CGContext {
    CGContext(data: nil, width: width, height: height, bitsPerComponent: 8, bytesPerRow: width * 4,
              space: srgb,
              bitmapInfo: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)!
}

/// The view drawn by AppKit into an opaque sRGB bitmap at `scale`.
func render(_ view: MatrixView, scale: Int) -> Pixels {
    let context = bitmap(Int(view.bounds.width) * scale, Int(view.bounds.height) * scale)
    context.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
    let graphics = NSGraphicsContext(cgContext: context, flipped: false)
    view.displayIgnoringOpacity(view.bounds, in: graphics)
    return Pixels(context)
}

/// The view drawn by AppKit into a one-page PDF: device space in points, so
/// TextKit puts its decorations on the point grid, as in a window.
func pdf(_ view: NSView) -> CGPDFPage {
    let data = NSMutableData()
    var box = CGRect(origin: .zero, size: view.bounds.size)
    let context = CGContext(consumer: CGDataConsumer(data: data as CFMutableData)!, mediaBox: &box, nil)!
    context.beginPDFPage(nil)
    view.displayIgnoringOpacity(view.bounds, in: NSGraphicsContext(cgContext: context, flipped: false))
    context.endPDFPage()
    context.closePDF()
    return CGPDFDocument(CGDataProvider(data: data as CFData)!)!.page(at: 1)!
}

/// The native picture at `scale`: the bitmap at 1x; above it the view's PDF
/// rasterized, whose decorations sit on the point grid as a window's do
/// (against the 2x window captures of 2026-12-07: 80 px of one glyph
/// differ; on the light side also the translucent row, by one or two
/// levels, 0.003 of its ink). At 1x the
/// PDF's glyphs land off the window's, so 1x keeps the bitmap, which
/// matches the window exactly.
func native(_ view: MatrixView, scale: Int) -> Pixels {
    if scale == 1 { return render(view, scale: 1) }
    let context = bitmap(Int(view.bounds.width) * scale, Int(view.bounds.height) * scale)
    context.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
    if view.smoothing == "off" { context.setShouldSmoothFonts(false) }
    context.drawPDFPage(pdf(view))
    return Pixels(context)
}

/// A horizontal segment TextKit stroked: its ends, centre and width, in
/// points, y down from the canvas's top.
struct Stroke {
    let x0: Double
    let x1: Double
    let y: Double
    let width: Double
}

/// What the PDF scan keeps between operators.
final class StrokeScan {
    var ctm = CGAffineTransform.identity
    var width: CGFloat = 1
    var saved: [(CGAffineTransform, CGFloat)] = []
    var point = CGPoint.zero
    var path: [(CGPoint, CGPoint)] = []
    var strokes: [Stroke] = []
}

func scan(_ info: UnsafeMutableRawPointer?) -> StrokeScan {
    Unmanaged<StrokeScan>.fromOpaque(info!).takeUnretainedValue()
}

func pop(_ scanner: CGPDFScannerRef, _ count: Int) -> [CGFloat] {
    var values = [CGFloat](repeating: 0, count: count)
    for i in (0 ..< count).reversed() {
        var v: CGPDFReal = 0
        if !CGPDFScannerPopNumber(scanner, &v) { fail("a PDF operator without its numbers") }
        values[i] = v
    }
    return values
}

/// Every horizontal segment stroked in the view's PDF (`q Q cm w m l S`;
/// fills and text are skipped). TextKit 1 strokes each underline piece and
/// each strikethrough as one butt-capped segment.
func strokes(_ view: NSView) -> [Stroke] {
    let table = CGPDFOperatorTableCreate()!
    CGPDFOperatorTableSetCallback(table, "q") { _, i in let s = scan(i); s.saved.append((s.ctm, s.width)) }
    CGPDFOperatorTableSetCallback(table, "Q") { _, i in
        let s = scan(i)
        if let (ctm, width) = s.saved.popLast() { (s.ctm, s.width) = (ctm, width) }
    }
    CGPDFOperatorTableSetCallback(table, "cm") { p, i in
        let (s, v) = (scan(i), pop(p, 6))
        s.ctm = CGAffineTransform(a: v[0], b: v[1], c: v[2], d: v[3], tx: v[4], ty: v[5]).concatenating(s.ctm)
    }
    CGPDFOperatorTableSetCallback(table, "w") { p, i in scan(i).width = pop(p, 1)[0] }
    CGPDFOperatorTableSetCallback(table, "m") { p, i in
        let (s, v) = (scan(i), pop(p, 2))
        s.point = CGPoint(x: v[0], y: v[1]).applying(s.ctm)
    }
    CGPDFOperatorTableSetCallback(table, "l") { p, i in
        let (s, v) = (scan(i), pop(p, 2))
        let to = CGPoint(x: v[0], y: v[1]).applying(s.ctm)
        s.path.append((s.point, to))
        s.point = to
    }
    CGPDFOperatorTableSetCallback(table, "S") { _, i in
        let s = scan(i)
        let scale = Double(sqrt(abs(s.ctm.a * s.ctm.d - s.ctm.b * s.ctm.c)))
        for (a, b) in s.path where abs(a.y - b.y) < 1e-6 {
            s.strokes.append(Stroke(x0: Double(min(a.x, b.x)), x1: Double(max(a.x, b.x)), y: Double(a.y),
                                    width: Double(s.width) * scale))
        }
        s.path = []
    }
    for op in ["f", "f*", "n", "s", "b", "b*", "B", "B*", "Do", "sh"] {
        CGPDFOperatorTableSetCallback(table, op) { _, i in scan(i).path = [] }
    }
    let page = pdf(view)
    let state = StrokeScan()
    let content = CGPDFContentStreamCreateWithPage(page)
    let scanner = CGPDFScannerCreate(content, table, Unmanaged.passUnretained(state).toOpaque())
    CGPDFScannerScan(scanner)
    CGPDFScannerRelease(scanner)
    CGPDFContentStreamRelease(content)
    let height = Double(page.getBoxRect(.mediaBox).height)
    return state.strokes.map { Stroke(x0: $0.x0, x1: $0.x1, y: height - $0.y, width: $0.width) }
}

/// One row's decorations as TextKit drew them, read from `all` (the view's
/// strokes): per stroke, its pieces from the pen as [start, end, centre
/// below the baseline, width] in points, the first piece's centre and
/// width, whether every piece shares them, and whether every edge is on
/// the point grid (snapped) or not (a hairline TextKit leaves unsnapped).
func geometry(_ row: Row, _ all: [Stroke]) -> [String: Any] {
    let (under, strike) = rowStrokes(row, all)
    let base = Double(row.baseline)
    var out: [String: Any] = ["row": row.id, "face": row.face.id, "kind": row.kind.rawValue,
                              "size_pt": Double(row.size), "baseline_pt": round4(base)]
    func stroke(_ pieces: [Stroke]) -> [String: Any] {
        let grid = { (v: Double) in abs(v - v.rounded()) < 1e-3 }
        let first = pieces[0]
        return [
            "centre_pt_below_baseline": round4(first.y - base),
            "thickness_pt": round4(first.width),
            "uniform": pieces.allSatisfy { abs($0.y - first.y) < 1e-4 && abs($0.width - first.width) < 1e-4 },
            "on_point_grid": pieces.allSatisfy { grid($0.width) && grid($0.y - $0.width / 2) },
            "pieces_pt_from_pen": pieces.map { [round4($0.x0 - Double(penX)), round4($0.x1 - Double(penX)),
                                                round4($0.y - base), round4($0.width)] },
        ]
    }
    if row.kind.strokes.underline {
        if under.isEmpty { fail("\(row.id): no underline in the PDF") }
        out["underline"] = stroke(under)
    }
    if row.kind.strokes.strike {
        if strike.isEmpty { fail("\(row.id): no strikethrough in the PDF") }
        out["strikethrough"] = stroke(strike)
    }
    return out
}

/// How far a raster's stroke rows (`profile`'s median ink per device row
/// from the baseline) are from the ink `pieces`' geometry predicts at
/// `scale`, for a stroke whose pieces share one geometry; nil otherwise.
func rasterDelta(_ measured: [(Int, Double)], _ pieces: [Stroke], row: Row, scale: Int, alpha: Double) -> Double? {
    guard let first = pieces.first,
          pieces.allSatisfy({ abs($0.y - first.y) < 1e-4 && abs($0.width - first.width) < 1e-4 })
    else { return nil }
    let s = Double(scale)
    let (top, bottom) = ((first.y - first.width / 2) * s, (first.y + first.width / 2) * s)
    let base = Int(row.baseline) * scale
    var predicted: [Int: Double] = [:]
    for r in Int(floor(top)) ..< Int(ceil(bottom)) {
        let cover = (min(bottom, Double(r + 1)) - max(top, Double(r))) * alpha
        if cover >= 0.02 { predicted[r - base] = cover }
    }
    let read = Dictionary(measured, uniquingKeysWith: { a, _ in a })
    return Set(predicted.keys).union(read.keys).map { abs((predicted[$0] ?? 0) - (read[$0] ?? 0)) }.max() ?? 0
}

/// The largest raster/geometry difference a stroke may show at 1x: the
/// 1x bitmap is validated against the window, so its rows must be the
/// geometry's (antialiased coverage of a hairline reads within this).
let rasterSlack = 0.03

/// `image` converted into an opaque sRGB bitmap of its own size.
func pixels(of image: CGImage) -> Pixels {
    let context = bitmap(image.width, image.height)
    context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
    return Pixels(context)
}

func writePNG(_ image: CGImage, _ url: URL) {
    guard let dest = CGImageDestinationCreateWithURL(url as CFURL, "public.png" as CFString, 1, nil) else {
        fail("cannot write \(url.path)")
    }
    CGImageDestinationAddImage(dest, image, nil)
    if !CGImageDestinationFinalize(dest) { fail("cannot finish \(url.path)") }
}

// MARK: Measuring (the same formulas as text_reference.rs)

func luma(_ p: (UInt8, UInt8, UInt8)) -> Double {
    0.2126 * Double(p.0) / 255 + 0.7152 * Double(p.1) / 255 + 0.0722 * Double(p.2) / 255
}

func luma(_ rgb: UInt32) -> Double {
    luma((UInt8((rgb >> 16) & 0xFF), UInt8((rgb >> 8) & 0xFF), UInt8(rgb & 0xFF)))
}

/// A pixel's ink against `bg`, in units of the full ink `ink`: encoded luma.
func ink(_ p: (UInt8, UInt8, UInt8), ink: UInt32, bg: UInt32) -> Double {
    (luma(bg) - luma(p)) / (luma(bg) - luma(ink))
}

func pxBox(_ row: Row, _ scale: Int) -> [Int] { row.box.map { Int($0) * scale } }

/// Optical weight: the summed ink over the row's box.
func weight(_ p: Pixels, _ row: Row, _ scale: Int, _ pol: Polarity) -> Double {
    let b = pxBox(row, scale)
    var sum = 0.0
    for y in b[1] ..< b[3] { for x in b[0] ..< b[2] { sum += ink(p.rgb(x, y), ink: pol.fg, bg: pol.bg) } }
    return sum
}

func round4(_ v: Double) -> Double { (v * 10_000).rounded() / 10_000 }

/// `JSONSerialization` writes 17 significant digits (13.2 comes out as
/// 13.199999999999999); rewrite each such number in its shortest form, which
/// parses back to the same double. Strings are matched first and copied
/// through, so a number inside one is left alone.
func shortestNumbers(_ data: Data) -> String {
    let text = String(data: data, encoding: .utf8)!
    let pattern = try! NSRegularExpression(
        pattern: #""(?:[^"\\]|\\.)*"|(?<=[:\[,\s])-?\d+\.\d{6,}(?:[eE][-+]?\d+)?(?=[,\]\}\s])"#)
    var result = ""
    var last = text.startIndex
    for match in pattern.matches(in: text, range: NSRange(text.startIndex..., in: text)) {
        let range = Range(match.range, in: text)!
        result += text[last ..< range.lowerBound]
        result += text[range].hasPrefix("\"") ? String(text[range]) : Double(text[range])!.description
        last = range.upperBound
    }
    return result + text[last...]
}

func writeJSON(_ object: Any, _ url: URL, options: JSONSerialization.WritingOptions) {
    let data = try! JSONSerialization.data(withJSONObject: object, options: options.union(.sortedKeys))
    try! (shortestNumbers(data) + (options.contains(.prettyPrinted) ? "\n" : "")).write(
        to: url, atomically: true, encoding: .utf8)
}

func same(_ a: (UInt8, UInt8, UInt8), _ b: (UInt8, UInt8, UInt8)) -> Bool { a == b }

func bgPixel(_ rgb: UInt32) -> (UInt8, UInt8, UInt8) {
    (UInt8((rgb >> 16) & 0xFF), UInt8((rgb >> 8) & 0xFF), UInt8(rgb & 0xFF))
}

/// A stroke's per-row ink in `stroke` (a render with only that stroke)
/// against `plain` (no stroke): the median over the columns the stroke
/// spans where `plain` has no ink at that row, so skipped columns do not
/// thin it. Rows are offsets from the baseline in device px (0 = the first
/// row below it).
func profile(stroke: Pixels, plain: Pixels, row: Row, scale: Int, inkRGB: UInt32, bg: UInt32)
    -> (rows: [(Int, Double)], span: (Int, Int), gaps: Int)
{
    let b = pxBox(row, scale)
    let base = Int(row.baseline) * scale
    let bgp = bgPixel(bg)
    var lo = Int.max, hi = Int.min
    for y in b[1] ..< b[3] {
        for x in b[0] ..< b[2] where !same(stroke.rgb(x, y), plain.rgb(x, y)) {
            lo = min(lo, x)
            hi = max(hi, x)
        }
    }
    if lo > hi { return ([], (0, 0), 0) }
    var rows: [(Int, Double)] = []
    for y in b[1] ..< b[3] {
        let column = (lo ... hi).filter { same(plain.rgb($0, y), bgp) }
            .map { ink(stroke.rgb($0, y), ink: inkRGB, bg: bg) }
            .sorted()
        if column.count >= 8, column[column.count / 2] >= 0.02 {
            rows.append((y - base, round4(column[column.count / 2])))
        }
    }
    // Skip-ink: columns inside the span (ends trimmed) where a full stroke
    // row has no ink in either render.
    let full = rows.filter { $0.1 >= 0.5 * (rows.map { $0.1 }.max() ?? 0) }.map { $0.0 + base }
    var gaps = 0
    if lo + 2 <= hi - 2 {
        for x in lo + 2 ... hi - 2
        where full.contains(where: { same(plain.rgb(x, $0), bgp) && same(stroke.rgb(x, $0), bgp) }) {
            gaps += 1
        }
    }
    return (rows, (lo, hi), gaps)
}

/// A stroke's rows (offset, ink), its thickness (the rows' ink over the
/// paint's alpha: a half-transparent stroke one row thick reads 1) and the
/// ink-weighted centre below the baseline.
func strokeSummary(_ rows: [(Int, Double)], alpha: Double) -> [String: Any] {
    let total = rows.reduce(0) { $0 + $1.1 }
    let centre = total > 0 ? rows.reduce(0) { $0 + (Double($1.0) + 0.5) * $1.1 } / total : 0
    return [
        "rows": rows.map { [$0.0, $0.1] as [Any] },
        "paint_alpha": alpha,
        "thickness_px": round4(total / alpha),
        "centre_px_below_baseline": round4(centre),
    ]
}

/// The glyph pixels under a stroke's full rows. With an accent stroke: the
/// share of them in the stroke's colour (1: the stroke draws over the
/// glyphs; 0: under them, or skipped there, which the gap columns tell).
/// With a translucent stroke in the ink: their ink with the stroke and
/// without (more with it: the stroke composites on its own, so a crossing
/// is darker).
func crossing(full: Pixels, plain: Pixels, strokeRows: [(Int, Double)], row: Row, scale: Int,
              pol: Polarity, strokeRGB: UInt32) -> [String: Any]
{
    let b = pxBox(row, scale)
    let base = Int(row.baseline) * scale
    let maxCov = strokeRows.map { $0.1 }.max() ?? 0
    let ys = strokeRows.filter { $0.1 >= 0.9 * maxCov }.map { $0.0 + base }
    let fg = bgPixel(pol.fg), stroke = bgPixel(strokeRGB)
    func dist(_ a: (UInt8, UInt8, UInt8), _ b: (UInt8, UInt8, UInt8)) -> Int {
        abs(Int(a.0) - Int(b.0)) + abs(Int(a.1) - Int(b.1)) + abs(Int(a.2) - Int(b.2))
    }
    var n = 0, inStroke = 0, withStroke = 0.0, without = 0.0
    // A glyph's interior: full ink, or half for the translucent row.
    let interior = row.kind == .translucent ? 0.45 : 0.95
    for y in ys {
        for x in b[0] ..< b[2] where ink(plain.rgb(x, y), ink: pol.fg, bg: pol.bg) >= interior {
            n += 1
            if dist(full.rgb(x, y), stroke) < dist(full.rgb(x, y), fg) { inStroke += 1 }
            withStroke += ink(full.rgb(x, y), ink: pol.fg, bg: pol.bg)
            without += ink(plain.rgb(x, y), ink: pol.fg, bg: pol.bg)
        }
    }
    guard n > 0 else { return ["glyph_pixels": 0] }
    if strokeRGB != pol.fg {
        return ["glyph_pixels": n, "share_in_stroke_colour": round4(Double(inStroke) / Double(n))]
    }
    return ["glyph_pixels": n, "ink_with_stroke": round4(withStroke / Double(n)),
            "ink_without_stroke": round4(without / Double(n))]
}

// MARK: render

/// The 2x readings in `readings.decorations` come from a bitmap, which
/// snaps strokes to its own device pixels; a window does not.
let nonNative2x = "not native: this bitmap snaps strokes to its device pixels, a window draws them on the "
    + "point grid; use readings.decoration_geometry times the scale"

/// The second drawing's 2x picture is the PDF's raster. Only its
/// decorations are known to be native: no window run has read its emoji
/// or text rows, and the emoji readings are drawn by the bitmap.
let pdfRasterNote = "native for decorations only; emoji and text rows are the PDF's raster, "
    + "not validated in a window"

/// The marked row is TextKit drawing an input method's clause attributes,
/// not marked text: an offscreen NSTextView draws none.
let markedNote = "layout-manager NSUnderlineStyle.thick emulation; an offscreen NSTextView draws no marked text"

/// A row's underline pieces and strikethrough among `all` (the view's
/// strokes): those inside its box, below and above its baseline.
func rowStrokes(_ row: Row, _ all: [Stroke]) -> (under: [Stroke], strike: [Stroke]) {
    let mine = all.filter { $0.y >= Double(row.box[1]) && $0.y < Double(row.box[3]) && $0.x1 > $0.x0 }
        .sorted { $0.x0 < $1.x0 }
    return (mine.filter { $0.y > Double(row.baseline) }, mine.filter { $0.y <= Double(row.baseline) })
}

/// How far the 1x ink at each piece's ends is from what `pieces` predict
/// (scale 1): on each piece's most covered device row, the end column and
/// its neighbours on both sides, skipping pixels where the undecorated
/// picture has glyph ink. This pins the pieces' x, which the stroke rows do
/// not see.
func endDelta(_ render: Pixels, plain: Pixels, _ pieces: [Stroke], inkRGB: UInt32, bg: UInt32,
              alpha: Double) -> Double
{
    func cover(_ p: Stroke, _ y: Int) -> Double {
        max(0, min(p.y + p.width / 2, Double(y + 1)) - max(p.y - p.width / 2, Double(y)))
    }
    let bgp = bgPixel(bg)
    var worst = 0.0
    for piece in pieces {
        let rows = Int(floor(piece.y - piece.width / 2)) ..< Int(ceil(piece.y + piece.width / 2))
        guard let y = rows.max(by: { cover(piece, $0) < cover(piece, $1) }) else { continue }
        let (first, last) = (Int(floor(piece.x0)), Int(ceil(piece.x1)) - 1)
        for x in [first - 1, first, first + 1, last - 1, last, last + 1]
            where x >= 0 && x < render.width && y >= 0 && y < render.height
        {
            guard same(plain.rgb(x, y), bgp) else { continue }
            // Each piece is stroked on its own, so two pieces sharing a
            // pixel composite over each other (0.544 and 0.456 read 0.75).
            let predicted = 1 - pieces.reduce(1.0) {
                $0 * (1 - max(0, min($1.x1, Double(x + 1)) - max($1.x0, Double(x))) * cover($1, y) * alpha)
            }
            worst = max(worst, abs(predicted - ink(render.rgb(x, y), ink: inkRGB, bg: bg)))
        }
    }
    return worst
}

/// Each decorated row's 1x picture against its geometry, across the 1x
/// renders seen so far: per row and stroke, the largest difference in the
/// stroke's rows (y and thickness) and at its pieces' ends (x). Limits: a
/// stroke whose pieces differ (the marked row's two weights) gets the end
/// check only, and a hairline inside one pixel row has its thickness
/// checked, not its centre.
struct RasterCheck {
    var worst: [String: Double] = [:]

    mutating func add(_ row: Row, _ all: [Stroke], plain: Pixels, under: Pixels, strike: Pixels,
                      inkRGB: UInt32, bg: UInt32)
    {
        let (u, s) = rowStrokes(row, all)
        let alpha = row.kind == .translucent ? 0.5 : 1
        for (name, pieces, render) in [("underline", u, under), ("strikethrough", s, strike)] where !pieces.isEmpty {
            let read = profile(stroke: render, plain: plain, row: row, scale: 1, inkRGB: inkRGB, bg: bg).rows
            if let d = rasterDelta(read, pieces, row: row, scale: 1, alpha: alpha) {
                worst["\(row.id) \(name)", default: 0] = max(worst["\(row.id) \(name)", default: 0], d)
            }
            let ends = endDelta(render, plain: plain, pieces, inkRGB: inkRGB, bg: bg, alpha: alpha)
            worst["\(row.id) \(name)_ends", default: 0] = max(worst["\(row.id) \(name)_ends", default: 0], ends)
        }
    }

    /// The row's entry, or a failure when its bitmap and geometry differ.
    func entry(_ row: Row) -> [String: Any] {
        var out: [String: Any] = [:]
        for name in ["underline", "strikethrough", "underline_ends", "strikethrough_ends"] {
            guard let d = worst["\(row.id) \(name)"] else { continue }
            if d > rasterSlack { fail("\(row.id): the 1x \(name) differs from the PDF's geometry by \(round4(d))") }
            out[name] = round4(d)
        }
        return out
    }
}

/// Each colour glyph of `row` drawn alone, with its CoreText bounds, ink
/// box, advance and the pen after it.
func emojiReadings(_ view: MatrixView, _ rows: [Row], scale: Int, pol: Polarity) -> [[String: Any]] {
    var out: [[String: Any]] = []
    for row in rows where row.kind == .emoji {
        let line = view.line(row)
        for index in 0 ..< line.glyphCount {
            let g = line.glyph(index)
            if !line.draws(index) || g.font.fontName == font(row.face, row.size).fontName { continue }
            let next = (index + 1 ..< line.glyphCount).first(where: line.draws).map { line.glyph($0).pen } ?? line.end
            view.variant = .glyph(row: row.id, index: index)
            let alone = render(view, scale: scale)
            var reading = emojiReading(alone, row: row, scale: scale, pol: pol, glyph: g)
            // The glyph alone in the bitmap: at 2x not the second drawing's
            // picture, which is the PDF's raster.
            reading["drawn_by"] = "bitmap"
            reading["pen_after_px"] = round4(Double(next) * Double(scale))
            reading["advance_px"] = round4(Double(next - g.pen) * Double(scale))
            out.append(reading)
        }
    }
    view.variant = .full
    return out
}

func runRender(out: URL, windowValidation: String) {
    let (available, missing) = faces()
    let (supplemental, missingSupplemental) = supplementalFaces()
    let (rows, height) = layoutRows(available)
    try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
    var pictures: [[String: Any]] = []
    var decorations: [[String: Any]] = []
    var emoji: [[String: Any]] = []
    var smoothingDefault: [[String: Any]] = []
    // TextKit's own decoration geometry, the same in either polarity.
    let strokes1 = strokes(MatrixView(rows: rows, polarity: polarities[0], height: height))
    var check1 = RasterCheck()
    for pol in polarities {
        let view = MatrixView(rows: rows, polarity: pol, height: height)
        for scale in scales {
            for arm in arms {
                view.smoothing = arm
                view.variant = .full
                let full = render(view, scale: scale)
                let file = "\(pol.id)-\(scale)x-smoothing-\(arm).png"
                writePNG(full.image, out.appendingPathComponent(file))
                pictures.append([
                    "file": file, "polarity": pol.id,
                    "fg": String(format: "#%06X", pol.fg), "bg": String(format: "#%06X", pol.bg),
                    "scale": scale, "smoothing": arm,
                    "width_px": full.width, "height_px": full.height,
                    "colorspace": CGColorSpace.sRGB as String,
                    "bitmap": "8 bpc BGRX (noneSkipFirst, 32-bit little-endian), opaque",
                    "view_opaque": view.isOpaque, "view_layer_backed": view.wantsLayer,
                    "layer_opaque": view.layer?.isOpaque ?? false,
                    "drawn_by": "NSView.displayIgnoringOpacity(_:in:), NSLayoutManager.drawGlyphs",
                ])
                // The decoration readings, from this picture's own renders.
                view.variant = .plain
                let plain = render(view, scale: scale)
                view.variant = .underlineOnly
                let under = render(view, scale: scale)
                view.variant = .strikeOnly
                let strike = render(view, scale: scale)
                for row in rows where row.kind.strokes.strike {
                    let strokeRGB = row.kind == .decoAccent ? accent : pol.fg
                    let u = profile(stroke: under, plain: plain, row: row, scale: scale, inkRGB: strokeRGB, bg: pol.bg)
                    let s = profile(stroke: strike, plain: plain, row: row, scale: scale, inkRGB: strokeRGB, bg: pol.bg)
                    let alpha = row.kind == .translucent ? 0.5 : 1
                    var reading: [String: Any] = [
                        "row": row.id, "picture": file, "baseline_px": Int(row.baseline) * scale,
                        "underline": strokeSummary(u.rows, alpha: alpha),
                        "strikethrough": strokeSummary(s.rows, alpha: alpha),
                        "underline_span_px": [u.span.0, u.span.1], "underline_skip_ink_gap_columns": u.gaps,
                        // The 1x bitmap is the window's picture; the 2x
                        // bitmap is not (the window validation of
                        // 2026-12-07).
                        "native": scale == 1,
                    ]
                    if scale != 1 { reading["native_note"] = nonNative2x }
                    if row.kind != .decorated {
                        reading["underline_crossing"] = crossing(full: under, plain: plain, strokeRows: u.rows, row: row, scale: scale, pol: pol, strokeRGB: strokeRGB)
                        reading["strikethrough_crossing"] = crossing(full: strike, plain: plain, strokeRows: s.rows, row: row, scale: scale, pol: pol, strokeRGB: strokeRGB)
                    }
                    if scale == 1 {
                        check1.add(row, strokes1, plain: plain, under: under, strike: strike, inkRGB: strokeRGB, bg: pol.bg)
                    }
                    decorations.append(reading)
                }
            }
            // Whether AppKit's default ("on") is the context's smoothing
            // turned on explicitly: same bytes or not.
            view.variant = .full
            view.smoothing = "on"
            let byDefault = render(view, scale: scale)
            let explicit = renderExplicitSmoothing(view, scale: scale)
            smoothingDefault.append(["polarity": pol.id, "scale": scale,
                                     "default_equals_explicit_on": byDefault.bytes == explicit.bytes])
            // Emoji: each emoji glyph alone, on the "on" arm.
            emoji += emojiReadings(view, rows, scale: scale, pol: pol)
        }
    }
    var geometries = rows.filter { $0.kind.strokes.underline }.map { row -> [String: Any] in
        var g = geometry(row, strokes1)
        g["drawing"] = 1
        g["raster_1x_max_delta"] = check1.entry(row)
        return g
    }
    // The second drawing: one polarity, smoothing off (the stroke readings
    // do not depend on either), at 1x (the bitmap) and 2x (native).
    let (rows2, width2, height2) = secondRows(available, supplemental)
    let pol = polarities[0]
    let view2 = MatrixView(rows: rows2, polarity: pol, height: height2, width: width2)
    view2.smoothing = "off"
    let strokes2 = strokes(view2)
    var pictures2: [[String: Any]] = []
    for scale in scales {
        view2.variant = .full
        let picture = native(view2, scale: scale)
        let file = "second-\(pol.id)-\(scale)x.png"
        writePNG(picture.image, out.appendingPathComponent(file))
        var entry: [String: Any] = [
            "file": file, "scale": scale, "width_px": picture.width, "height_px": picture.height,
            "drawn_by": scale == 1 ? "NSView.displayIgnoringOpacity(_:in:) into the bitmap"
                : "the view's PDF, rasterized (decorations on the point grid, as a window draws them)",
        ]
        if scale != 1 { entry["native_note"] = pdfRasterNote }
        pictures2.append(entry)
        emoji += emojiReadings(view2, rows2, scale: scale, pol: pol)
    }
    view2.variant = .plain
    let plain2 = render(view2, scale: 1)
    view2.variant = .underlineOnly
    let under2 = render(view2, scale: 1)
    view2.variant = .strikeOnly
    let strike2 = render(view2, scale: 1)
    view2.variant = .full
    var check2 = RasterCheck()
    for row in rows2 where row.kind.strokes.underline {
        check2.add(row, strokes2, plain: plain2, under: under2, strike: strike2, inkRGB: pol.fg, bg: pol.bg)
    }
    for row in rows2 where row.kind.strokes.underline {
        var g = geometry(row, strokes2)
        g["drawing"] = 2
        g["raster_1x_max_delta"] = check2.entry(row)
        if row.kind == .underlineEmoji {
            // Each colour glyph's CoreText bounds and pens, from the pen.
            let line = view2.line(row)
            g["colour_glyphs_pt_from_pen"] = (0 ..< line.glyphCount).filter(line.draws).compactMap { i -> [Double]? in
                let glyph = line.glyph(i)
                guard glyph.font.fontName != font(row.face, row.size).fontName else { return nil }
                var id = glyph.id
                var rect = CGRect.zero
                CTFontGetBoundingRectsForGlyphs(ctFont(glyph.font), .horizontal, &id, &rect, 1)
                let next = (i + 1 ..< line.glyphCount).first(where: line.draws).map { line.glyph($0).pen } ?? line.end
                return [glyph.pen + rect.minX, glyph.pen + rect.maxX, glyph.pen, next].map { round4(Double($0 - penX)) }
            }
        }
        if row.kind == .marked {
            g["native_note"] = markedNote
            // The two clauses' pen spans, from the pen.
            let line = view2.line(row)
            let clause = line.glyph(markedClause).pen - penX
            g["clauses_pt_from_pen"] = [[0, round4(Double(clause))], [round4(Double(clause)), round4(Double(line.end - penX))]]
        }
        geometries.append(g)
    }
    func rowEntry(_ row: Row) -> [String: Any] {
        var entry: [String: Any] = [
            "id": row.id, "face": row.face.id, "gated": row.face.gated, "kind": row.kind.rawValue,
            "size_pt": Double(row.size), "text": row.text, "baseline_pt": Int(row.baseline),
            "box_pt": row.box.map { Int($0) },
        ]
        if row.kind == .marked { entry["native_note"] = markedNote }
        return entry
    }
    let doc: [String: Any] = [
        "schema": 1,
        "tool": toolFile,
        "conditions": conditions(missing: missing + missingSupplemental, windowValidation: windowValidation),
        "canvas_pt": [Int(canvasWidth), Int(height)],
        "pen_x_pt": Int(penX),
        "faces": (available + supplemental).map(faceFacts),
        "rows": rows.map(rowEntry),
        "pictures": pictures,
        "second_drawing": [
            "canvas_pt": [Int(width2), Int(height2)], "pen_x_pt": Int(penX),
            "polarity": pol.id, "fg": String(format: "#%06X", pol.fg), "bg": String(format: "#%06X", pol.bg),
            "smoothing": "off", "rows": rows2.map(rowEntry), "pictures": pictures2,
        ],
        "readings": ["decorations": decorations, "decoration_geometry": geometries, "emoji": emoji,
                     "smoothing_default": smoothingDefault],
    ]
    writeJSON(doc, out.appendingPathComponent("reference.json"), options: [.prettyPrinted, .withoutEscapingSlashes])
    print("wrote \(pictures.count + pictures2.count) pictures and reference.json to \(out.path)")
}

// MARK: fit

/// What CoreText reports for `face` at `size`, in points (y up): the inputs
/// a decoration rule may read.
func metrics(_ face: Face, _ size: CGFloat) -> [String: Any] {
    let f = font(face, size)
    let ct = ctFont(f)
    let os2 = table(f, kCTFontTableOS2)
    let units = Double(CTFontGetUnitsPerEm(ct))
    func scaled(_ v: Int?) -> Any { v.map { round4(Double($0) / units * Double(size)) as Any } ?? NSNull() }
    return [
        "underline_position": round4(Double(CTFontGetUnderlinePosition(ct))),
        "underline_thickness": round4(Double(CTFontGetUnderlineThickness(ct))),
        "x_height": round4(Double(CTFontGetXHeight(ct))),
        "cap_height": round4(Double(CTFontGetCapHeight(ct))),
        "ascent": round4(Double(CTFontGetAscent(ct))),
        "descent": round4(Double(CTFontGetDescent(ct))),
        "leading": round4(Double(CTFontGetLeading(ct))),
        "os2_strikeout_position": scaled(i16(os2, 28)),
        "os2_strikeout_size": scaled(i16(os2, 26)),
    ]
}

/// The sweep behind FIT.md: each fit face's decorated line at every whole
/// size from 5 to 48 pt, Tuffy from 13.1 to 15.9 pt in tenths (its
/// underline crosses the hairline threshold there), and at six sizes with
/// the baseline moved off the point grid in eighths. Geometry comes from
/// the PDF and is checked against the 1x bitmap row by row. `fit.json` is
/// `{conditions, rows}`: the conditions `reference.json` records, then one
/// row per line. With `phaseSweep`, instead: 13, 16, 20 and 32 pt with the
/// baseline moved in 64ths of a point, into `fit-phases.json` (1,280 rows,
/// not kept in the repository; FIT.md cites it).
func runFit(out: URL, phaseSweep: Bool, windowValidation: String) {
    let (base, missingBase) = faces()
    let (supplemental, missing) = supplementalFaces()
    if !missing.isEmpty { fail("the fit needs \(missing.joined(separator: ", "))") }
    let pol = polarities[0]
    var lines: [String] = []
    for face in base.filter({ $0.id != "jbmono" }) + supplemental {
        var plan: [(CGFloat, CGFloat)] = (5 ... 48).map { (CGFloat($0), 0) }
        if face.id == "tuffy" { plan += (131 ... 159).filter { $0 % 10 != 0 }.map { (CGFloat($0) / 10, 0) } }
        for size: CGFloat in [9, 13, 16, 20, 32, 48] { plan += (1 ... 7).map { (size, CGFloat($0) / 8) } }
        if phaseSweep {
            plan = [13, 16, 20, 32].flatMap { size in (0 ..< 64).map { (CGFloat(size), CGFloat($0) / 64) } }
        }
        var stack = Stack(width: 1000)
        for (size, phase) in plan {
            stack.add("\(face.id)-\(size)-\(phase)", face, .decorated, size, decoLine, phase: phase)
        }
        let view = MatrixView(rows: stack.rows, polarity: pol, height: stack.y, width: stack.width)
        let all = strokes(view)
        view.variant = .plain
        let plain = render(view, scale: 1)
        view.variant = .underlineOnly
        let under = render(view, scale: 1)
        view.variant = .strikeOnly
        let strike = render(view, scale: 1)
        var check = RasterCheck()
        for (row, (size, phase)) in zip(stack.rows, plan) {
            check.add(row, all, plain: plain, under: under, strike: strike, inkRGB: pol.fg, bg: pol.bg)
            var g = geometry(row, all)
            for name in ["underline", "strikethrough"] {
                var stroke = g[name] as! [String: Any]
                stroke["pieces"] = (stroke.removeValue(forKey: "pieces_pt_from_pen") as! [Any]).count
                g[name] = stroke
            }
            g["row"] = nil
            g["kind"] = nil
            g["size_pt"] = round4(Double(size))
            g["baseline_phase_pt"] = Double(phase)
            g["metrics_pt"] = metrics(face, size)
            // TextKit's own line metrics: the baseline's offset from the
            // line fragment's top, and the fragment's height.
            let fragment = view.line(row)
            g["textkit_line_pt"] = [
                "baseline_offset": round4(Double(fragment.manager.location(forGlyphAt: 0).y)),
                "height": round4(Double(fragment.manager.lineFragmentRect(forGlyphAt: 0, effectiveRange: nil).height)),
            ]
            g["raster_1x_max_delta"] = check.entry(row)
            lines.append(shortestNumbers(try! JSONSerialization.data(withJSONObject: g, options: [.sortedKeys])))
        }
    }
    try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
    let file = out.appendingPathComponent(phaseSweep ? "fit-phases.json" : "fit.json")
    let recorded = conditions(missing: missingBase, windowValidation: windowValidation)
    let head = shortestNumbers(try! JSONSerialization.data(withJSONObject: recorded,
                                                           options: [.sortedKeys, .withoutEscapingSlashes]))
    try! ("{\"conditions\":" + head + ",\n\"rows\":[\n" + lines.joined(separator: ",\n") + "\n]}\n")
        .write(to: file, atomically: true, encoding: .utf8)
    print("wrote \(lines.count) fit rows to \(file.path)")
}

func renderExplicitSmoothing(_ view: MatrixView, scale: Int) -> Pixels {
    let context = bitmap(Int(view.bounds.width) * scale, Int(view.bounds.height) * scale)
    context.scaleBy(x: CGFloat(scale), y: CGFloat(scale))
    context.setAllowsFontSmoothing(true)
    context.setShouldSmoothFonts(true)
    let graphics = NSGraphicsContext(cgContext: context, flipped: false)
    view.displayIgnoringOpacity(view.bounds, in: graphics)
    return Pixels(context)
}

/// One emoji glyph drawn alone: its ink (the pixels that differ from the
/// background, so a white pixel on the light pair is not ink) and
/// CoreText's bounds for the glyph with the mean over them, which counts
/// every pixel and compares like with like across polarities.
func emojiReading(_ p: Pixels, row: Row, scale: Int, pol: Polarity, glyph: Glyph) -> [String: Any] {
    let b = pxBox(row, scale)
    let bgp = bgPixel(pol.bg)
    var x0 = Int.max, y0 = Int.max, x1 = Int.min, y1 = Int.min
    var n = 0
    var sum = (0.0, 0.0, 0.0)
    for y in b[1] ..< b[3] {
        for x in b[0] ..< b[2] where !same(p.rgb(x, y), bgp) {
            let c = p.rgb(x, y)
            x0 = min(x0, x); y0 = min(y0, y); x1 = max(x1, x + 1); y1 = max(y1, y + 1)
            n += 1
            sum = (sum.0 + Double(c.0), sum.1 + Double(c.1), sum.2 + Double(c.2))
        }
    }
    let s = Double(scale)
    let pen = Double(glyph.pen) * s
    let base = Int(row.baseline) * scale
    var reading: [String: Any] = [
        "row": row.id, "polarity": pol.id, "scale": scale, "text": glyph.text,
        "font": glyph.font.fontName, "font_size_pt": Double(glyph.font.pointSize),
        "pen_px": round4(pen), "baseline_px": base, "ink_pixels": n,
    ]
    if n > 0 {
        // Relative to the pen and the baseline (y down), device px.
        reading["ink_box_px"] = [round4(Double(x0) - pen), y0 - base, round4(Double(x1) - pen), y1 - base]
        reading["ink_bottom_below_baseline_px"] = y1 - base
        reading["mean_srgb_of_ink"] = [round4(sum.0 / Double(n)), round4(sum.1 / Double(n)), round4(sum.2 / Double(n))]
    }
    var id = glyph.id
    var rect = CGRect.zero
    CTFontGetBoundingRectsForGlyphs(ctFont(glyph.font), .horizontal, &id, &rect, 1)
    if !rect.isEmpty {
        // CoreText's bounds (y up from the baseline), as device px relative
        // to the pen and the baseline (y down), and the mean over every
        // pixel of those bounds rounded out to whole pixels.
        let bounds = [rect.minX * s, -rect.maxY * s, rect.maxX * s, -rect.minY * s].map { round4(Double($0)) }
        reading["coretext_bounds_px"] = bounds
        let xs = max(b[0], Int((pen + bounds[0]).rounded(.down))) ..< min(b[2], Int((pen + bounds[2]).rounded(.up)))
        let ys = max(b[1], base + Int(bounds[1].rounded(.down))) ..< min(b[3], base + Int(bounds[3].rounded(.up)))
        var all = (0.0, 0.0, 0.0)
        for y in ys { for x in xs { let c = p.rgb(x, y); all = (all.0 + Double(c.0), all.1 + Double(c.1), all.2 + Double(c.2)) } }
        let count = Double(xs.count * ys.count)
        if count > 0 {
            reading["mean_srgb_over_bounds"] = [round4(all.0 / count), round4(all.1 / count), round4(all.2 / count)]
        }
    }
    return reading
}

func sysctl(_ name: String) -> String {
    var size = 0
    sysctlbyname(name, nil, &size, nil, 0)
    var buffer = [CChar](repeating: 0, count: max(size, 1))
    sysctlbyname(name, &buffer, &size, nil, 0)
    return String(cString: buffer)
}

/// The `AppleFontSmoothing` value as recorded: null when absent, a number
/// when it is one (or a string holding one), else the string as found, which
/// the test refuses as an unknown condition.
func smoothingValue() -> Any {
    let value = CFPreferencesCopyAppValue("AppleFontSmoothing" as CFString, kCFPreferencesAnyApplication)
    if value == nil { return NSNull() }
    if let number = value as? NSNumber { return number }
    if let text = value as? String { return Int(text).map { NSNumber(value: $0) } ?? text }
    return String(describing: value!)
}

let toolFile = "crates/kui-app/tools/coretext-ref/render.swift"

/// `git` in the repository: its output, trimmed; nil when it fails.
func git(_ arguments: [String]) -> String? {
    let process = Process()
    process.executableURL = URL(fileURLWithPath: "/usr/bin/git")
    process.arguments = ["-C", repoRoot.path] + arguments
    let pipe = Pipe()
    process.standardOutput = pipe
    process.standardError = FileHandle.nullDevice
    guard (try? process.run()) != nil else { return nil }
    let output = pipe.fileHandleForReading.readDataToEndOfFile()
    process.waitUntilExit()
    guard process.terminationStatus == 0 else { return nil }
    return String(data: output, encoding: .utf8)?.trimmingCharacters(in: .whitespacesAndNewlines)
}

/// The last commit that changed this tool, which the files were drawn by;
/// "+modified" when the working copy differs from it (a broken copy, or
/// work in progress), "unknown" outside a git checkout.
func toolCommit() -> String {
    guard let commit = git(["log", "-1", "--format=%H", "--", toolFile]), !commit.isEmpty else {
        return "unknown"
    }
    return git(["diff", "--quiet", "HEAD", "--", toolFile]) != nil ? commit : commit + "+modified"
}

/// What both `reference.json` and `fit.json` record about how they were
/// drawn; the test refuses either without it.
func conditions(missing: [String], windowValidation: String) -> [String: Any] {
    let v = ProcessInfo.processInfo.operatingSystemVersion
    return [
        "tool_commit": toolCommit(),
        "macos_version": "\(v.majorVersion).\(v.minorVersion).\(v.patchVersion)",
        "macos_build": sysctl("kern.osversion"),
        // Absent (null) means smoothing on; 0 means off (System Settings'
        // "Use font smoothing when available" unchecked).
        "apple_font_smoothing": smoothingValue(),
        "text_system": "TextKit 1 (NSLayoutManager), lineFragmentPadding 0",
        "smoothing_arms": "on: the context as AppKit leaves it; off: setShouldSmoothFonts(false) in draw(_:)",
        "advisory_missing": missing,
        "hardware": sysctl("hw.model"),
        // Recorded, not used: the pictures do not depend on it. Offscreen,
        // TextKit snaps its strokes to the bitmap's own device pixels (1x
        // or 2x, whatever the main screen's scale); a window snaps them to
        // the point grid at any scale (the window validation of 2026-12-07,
        // with the main screen at 1x and at 2x).
        "main_screen_backing_scale": Double(NSScreen.main?.backingScaleFactor ?? 0),
        "decoration_grid": "bitmap pictures: device pixels (native at 1x only); "
            + "readings.decoration_geometry and the second drawing's 2x picture: points, as a window",
        // Whether these offscreen pictures were checked against a real
        // window (`render validate`), and its result.
        "window_validation": windowValidation,
    ]
}

// MARK: validate

@available(macOS 14.0, *)
@MainActor
func capture(_ window: NSWindow, width: Int, height: Int) async throws -> CGImage {
    let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: true)
    guard let target = content.windows.first(where: { $0.windowID == CGWindowID(window.windowNumber) }) else {
        fail("ScreenCaptureKit does not list window \(window.windowNumber)")
    }
    let config = SCStreamConfiguration()
    config.width = width
    config.height = height
    config.showsCursor = false
    config.colorSpaceName = CGColorSpace.sRGB
    config.ignoreShadowsSingleWindow = true
    config.captureResolution = .best
    return try await SCScreenshotManager.captureImage(
        contentFilter: SCContentFilter(desktopIndependentWindow: target), configuration: config)
}

@available(macOS 14.0, *)
@MainActor
func runValidation(out: URL) async {
    let (available, _) = faces()
    let all = layoutRows(available).rows
    // The gated text rows and the rows decorated in the ink, re-stacked
    // from the top.
    var rows: [Row] = []
    var y: CGFloat = 4
    for row in all where row.face.gated && [.text, .decorated, .translucent].contains(row.kind) {
        let shift = y - row.box[1]
        rows.append(Row(id: row.id, face: row.face, kind: row.kind, size: row.size, text: row.text,
                        baseline: row.baseline + shift,
                        box: [row.box[0], row.box[1] + shift, row.box[2], row.box[3] + shift]))
        y = row.box[3] + shift + 4
    }
    try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
    var results: [[String: Any]] = []
    var worst = 0.0
    var scalesRead = Set<Int>()
    var shifted: [String] = []
    func number(_ screen: NSScreen?) -> UInt32? {
        (screen?.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value
    }
    for (index, screen) in NSScreen.screens.enumerated() {
        for pol in polarities {
            let view = MatrixView(rows: rows, polarity: pol, height: y)
            // Global coordinates: without `screen:`, AppKit does not offset
            // the rect by the screen's origin a second time.
            let frame = NSRect(x: screen.visibleFrame.minX + 40, y: screen.visibleFrame.maxY - 40 - y,
                               width: canvasWidth, height: y)
            let window = NSWindow(contentRect: frame, styleMask: [.borderless], backing: .buffered,
                                  defer: false)
            window.colorSpace = .sRGB
            window.isOpaque = true
            window.backgroundColor = color(pol.bg)
            window.contentView = view
            window.orderFrontRegardless()
            view.display()
            try? await Task.sleep(nanoseconds: 700_000_000)
            guard number(window.screen) == number(screen) else {
                window.orderOut(nil)
                fail("the window for screen \(index) landed on another screen")
            }
            let scale = Int(window.backingScaleFactor)
            let shot: CGImage
            do {
                shot = try await capture(window, width: Int(canvasWidth) * scale, height: Int(y) * scale)
            } catch {
                fail("capture failed: \(error)")
            }
            window.orderOut(nil)
            let captured = pixels(of: shot)
            let file = "window-screen\(index)-\(pol.id)-\(scale)x.png"
            writePNG(captured.image, out.appendingPathComponent(file))
            scalesRead.insert(scale)
            // The weight is summed against the polarity's background: a
            // capture whose background moved would fail the bar for the
            // wrong reason.
            let corner = captured.rgb(0, 0)
            if !same(corner, bgPixel(pol.bg)) {
                shifted.append("\(file): corner \(corner), background \(bgPixel(pol.bg))")
            }
            view.smoothing = "on"
            let offscreen = native(view, scale: scale)
            writePNG(offscreen.image, out.appendingPathComponent("native-screen\(index)-\(pol.id)-\(scale)x.png"))
            for row in rows {
                let w = weight(captured, row, scale, pol)
                let o = weight(offscreen, row, scale, pol)
                let ratio = o > 0 ? w / o : 0
                worst = max(worst, abs(ratio - 1))
                results.append(["screen": index, "polarity": pol.id, "scale": scale, "row": row.id,
                                "window_weight": round4(w), "offscreen_weight": round4(o),
                                "ratio": round4(ratio)])
            }
        }
    }
    // Exit 0: pass; 2: a row past the bar; 4: a scale not read (connect a
    // 1x or 2x screen); 5: a capture's background moved.
    let missingScales = Set(scales).subtracting(scalesRead).sorted()
    let verdict: (String, Int32) = !shifted.isEmpty ? ("CAPTURE COLOUR-SHIFTED", 5)
        : worst > 0.01 ? ("FAIL", 2)
        : !missingScales.isEmpty ? ("INCOMPLETE (no \(missingScales.map { "\($0)x" }.joined(separator: ", ")) screen)", 4)
        : ("PASS", 0)
    let doc: [String: Any] = ["conditions": conditions(missing: [], windowValidation: "this run"),
                              "rows": results, "scales_read": scalesRead.sorted(),
                              "colour_shifted_captures": shifted,
                              "worst_abs_ratio_minus_one": round4(worst), "verdict": verdict.0]
    writeJSON(doc, out.appendingPathComponent("validation.json"), options: [.prettyPrinted])
    shifted.forEach { print("colour-shifted capture: \($0)") }
    print("validation: worst |window/offscreen - 1| = \(round4(worst)) (bar 0.01), scales read "
        + "\(scalesRead.sorted()): \(verdict.0)")
    exit(verdict.1)
}

// MARK: main

var args = Array(CommandLine.arguments.dropFirst())
func option(_ name: String) -> String? {
    guard let i = args.firstIndex(of: name), i + 1 < args.count else { return nil }
    return args[i + 1]
}
if let repo = option("--repo") { repoRoot = URL(fileURLWithPath: repo).standardizedFileURL }
let command = args.first ?? "help"
switch command {
case "render":
    guard let out = option("--out") else { fail("render needs --out <dir>") }
    runRender(out: URL(fileURLWithPath: out), windowValidation: option("--window-validation") ?? "not run")
case "fit":
    guard let out = option("--out") else { fail("fit needs --out <dir>") }
    runFit(out: URL(fileURLWithPath: out), phaseSweep: CommandLine.arguments.contains("--phase-sweep"),
           windowValidation: option("--window-validation") ?? "not run")
case "preflight":
    let granted = CGPreflightScreenCaptureAccess()
    print("screen capture access: \(granted ? "granted" : "not granted (validate needs Screen Recording for the launching app)")")
    exit(granted ? 0 : 1)
case "validate":
    guard let out = option("--out") else { fail("validate needs --out <dir>") }
    if !CGPreflightScreenCaptureAccess() {
        if args.contains("--request-access") {
            _ = CGRequestScreenCaptureAccess()
            print("asked for Screen Recording; grant it, then run validate again")
        } else {
            print("validate needs Screen Recording for the launching app; no window was opened. "
                + "Grant it in System Settings > Privacy & Security > Screen Recording, "
                + "or run again with --request-access to be prompted.")
        }
        exit(3)
    }
    guard #available(macOS 14.0, *) else { fail("validate needs macOS 14") }
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    Task { @MainActor in await runValidation(out: URL(fileURLWithPath: out)) }
    app.run()
default:
    print("usage: render (render --out <dir> [--window-validation <result>] | "
        + "fit --out <dir> [--window-validation <result>] [--phase-sweep] | "
        + "preflight | validate --out <dir> [--request-access]) [--repo <root>]")
    exit(command == "help" ? 0 : 1)
}
