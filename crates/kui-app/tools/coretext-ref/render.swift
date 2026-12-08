// CoreText reference pictures for KUI's text (roadmap 1.13b, PR C1).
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
// tracking) and JetBrains Mono when its plain build is installed.
//
// From the repository root (no window opens, nothing prompts):
//   mkdir -p target/coretext-ref
//   swiftc -O -swift-version 5 -o target/coretext-ref/render \
//     crates/kui-app/tools/coretext-ref/render.swift
//   target/coretext-ref/render render --repo . --out crates/kui-app/tests/data/coretext
//   target/coretext-ref/render preflight   # may this process capture its window?
//
// The one-time validation (design note 1.13b §4.4) opens one opaque,
// borderless sRGB window per screen and polarity, captures it with
// ScreenCaptureKit and compares the optical weight of each gated text row
// and each row decorated in the ink with the offscreen picture at that
// screen's scale (pass: every row within 1 %). A 1x reading needs a 1x
// screen connected.
// It refuses to open a window when the launching app lacks Screen Recording,
// unless `--request-access` is given, which shows the system prompt once.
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
}

let jetbrainsCandidates = [
    NSString(string: "~/Library/Fonts/JetBrainsMono-Regular.ttf").expandingTildeInPath,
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
    if let path = jetbrainsCandidates.first(where: { FileManager.default.fileExists(atPath: $0) }) {
        available.append(Face(id: "jbmono", gated: false, source: .file(path), kuiFile: path))
    } else {
        missing.append("jbmono")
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

func layoutRows(_ faces: [Face]) -> (rows: [Row], height: CGFloat) {
    var rows: [Row] = []
    var y: CGFloat = 4
    func add(_ id: String, _ face: Face, _ kind: Kind, _ size: CGFloat, _ text: String) {
        let above = ceil(size * (kind == .emoji ? 1.3 : 1.05)) + 3
        let below = ceil(size * (kind == .emoji ? 0.5 : 0.4)) + 3
        let baseline = y + above
        rows.append(Row(id: id, face: face, kind: kind, size: size, text: text, baseline: baseline,
                        box: [4, y, canvasWidth - 4, baseline + below]))
        y = baseline + below + 4
    }
    for face in faces {
        for size in sizes {
            add("\(face.id)-\(Int(size))", face, .text, size, textLine)
        }
    }
    let plex = faces[0]
    let tuffy = faces[1]
    add("plex-13-decorated", plex, .decorated, 13, decoLine)
    add("tuffy-13-decorated", tuffy, .decorated, 13, decoLine)
    add("plex-13-translucent", plex, .translucent, 13, decoLine)
    add("plex-13-deco-accent", plex, .decoAccent, 13, decoLine)
    add("plex-13-emoji", plex, .emoji, 13, emojiLine)
    return (rows, y)
}

// MARK: Fonts

var repoRoot = URL(fileURLWithPath: FileManager.default.currentDirectoryPath)

func fail(_ message: String) -> Never {
    FileHandle.standardError.write("render.swift: \(message)\n".data(using: .utf8)!)
    exit(1)
}

func path(_ file: String) -> URL {
    file.hasPrefix("/") ? URL(fileURLWithPath: file) : repoRoot.appendingPathComponent(file)
}

func font(_ face: Face, _ size: CGFloat) -> NSFont {
    switch face.source {
    case .system:
        return NSFont.systemFont(ofSize: size)
    case .file(let file):
        let url = path(file)
        guard let descriptors = CTFontManagerCreateFontDescriptorsFromURL(url as CFURL) as? [CTFontDescriptor],
              let descriptor = descriptors.first
        else { fail("cannot read a face from \(url.path)") }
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

/// What a face's tables say about its decorations, in font units, and the
/// file CoreText drew it from.
func faceFacts(_ face: Face) -> [String: Any] {
    let f = font(face, 13)
    let ct = ctFont(f)
    let url = (CTFontCopyAttribute(ct, kCTFontURLAttribute) as? URL)?.path ?? "unknown"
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

    /// Whether glyph `index` draws: not the null glyph TextKit gives the
    /// rest of a multi-unit cluster, nor a control character.
    func draws(_ index: Int) -> Bool {
        manager.propertyForGlyph(at: index).isDisjoint(with: [.null, .controlCharacter])
    }

    func draw(_ range: NSRange? = nil) {
        manager.drawGlyphs(forGlyphRange: range ?? NSRange(location: 0, length: glyphCount), at: origin)
    }

    /// Glyph `index`'s pen x, its characters and the font they draw in.
    func glyph(_ index: Int) -> (pen: CGFloat, text: String, font: NSFont) {
        let chars = manager.characterRange(forGlyphRange: NSRange(location: index, length: 1),
                                           actualGlyphRange: nil)
        let font = storage.attribute(.font, at: chars.location, effectiveRange: nil) as! NSFont
        let text = (storage.string as NSString).substring(with: chars)
        let fragment = manager.lineFragmentRect(forGlyphAt: index, effectiveRange: nil)
        return (origin.x + fragment.minX + manager.location(forGlyphAt: index).x, text, font)
    }
}

final class MatrixView: NSView {
    let rows: [Row]
    let polarity: Polarity
    var smoothing = "on"
    var variant = Variant.full

    init(rows: [Row], polarity: Polarity, height: CGFloat) {
        self.rows = rows
        self.polarity = polarity
        super.init(frame: NSRect(x: 0, y: 0, width: canvasWidth, height: height))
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
        let decorated = [.decorated, .translucent, .decoAccent].contains(row.kind)
        if decorated && variant != .plain {
            if variant != .strikeOnly { attrs[.underlineStyle] = NSUnderlineStyle.single.rawValue }
            if variant != .underlineOnly { attrs[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
            if row.kind == .decoAccent {
                attrs[.underlineColor] = color(accent)
                attrs[.strikethroughColor] = color(accent)
            }
        }
        return Line(NSAttributedString(string: row.text, attributes: attrs), pen: penX, baseline: row.baseline)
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

func same(_ a: (UInt8, UInt8, UInt8), _ b: (UInt8, UInt8, UInt8)) -> Bool { a == b }

func bgPixel(_ rgb: UInt32) -> (UInt8, UInt8, UInt8) {
    (UInt8((rgb >> 16) & 0xFF), UInt8((rgb >> 8) & 0xFF), UInt8(rgb & 0xFF))
}

/// A stroke's per-row coverage in `stroke` (a render with only that
/// stroke) against `plain` (no stroke), over the columns the stroke spans
/// where `plain` has no ink at that row; rows are offsets from the
/// baseline in device px (0 = the first row below it).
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
        var sum = 0.0, n = 0
        for x in lo ... hi where same(plain.rgb(x, y), bgp) {
            sum += ink(stroke.rgb(x, y), ink: inkRGB, bg: bg)
            n += 1
        }
        if n >= 8, sum / Double(n) >= 0.02 { rows.append((y - base, round4(sum / Double(n)))) }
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

func strokeSummary(_ rows: [(Int, Double)]) -> [String: Any] {
    let total = rows.reduce(0) { $0 + $1.1 }
    let centre = total > 0 ? rows.reduce(0) { $0 + (Double($1.0) + 0.5) * $1.1 } / total : 0
    return [
        "rows": rows.map { [$0.0, $0.1] as [Any] },
        "thickness_px": round4(total),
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

func runRender(out: URL) {
    let (available, missing) = faces()
    let (rows, height) = layoutRows(available)
    try? FileManager.default.createDirectory(at: out, withIntermediateDirectories: true)
    var pictures: [[String: Any]] = []
    var decorations: [[String: Any]] = []
    var emoji: [[String: Any]] = []
    var smoothingDefault: [[String: Any]] = []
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
                for row in rows where [.decorated, .translucent, .decoAccent].contains(row.kind) {
                    let strokeRGB = row.kind == .decoAccent ? accent : pol.fg
                    let u = profile(stroke: under, plain: plain, row: row, scale: scale, inkRGB: strokeRGB, bg: pol.bg)
                    let s = profile(stroke: strike, plain: plain, row: row, scale: scale, inkRGB: strokeRGB, bg: pol.bg)
                    var reading: [String: Any] = [
                        "row": row.id, "picture": file, "baseline_px": Int(row.baseline) * scale,
                        "underline": strokeSummary(u.rows), "strikethrough": strokeSummary(s.rows),
                        "underline_span_px": [u.span.0, u.span.1], "underline_skip_ink_gap_columns": u.gaps,
                    ]
                    if row.kind != .decorated {
                        reading["underline_crossing"] = crossing(full: under, plain: plain, strokeRows: u.rows, row: row, scale: scale, pol: pol, strokeRGB: strokeRGB)
                        reading["strikethrough_crossing"] = crossing(full: strike, plain: plain, strokeRows: s.rows, row: row, scale: scale, pol: pol, strokeRGB: strokeRGB)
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
            for row in rows where row.kind == .emoji {
                let line = view.line(row)
                for index in 0 ..< line.glyphCount {
                    let g = line.glyph(index)
                    if !line.draws(index) || g.font.fontName == font(row.face, row.size).fontName { continue }
                    view.variant = .glyph(row: row.id, index: index)
                    let alone = render(view, scale: scale)
                    emoji.append(emojiReading(alone, row: row, scale: scale, pol: pol, glyph: g))
                }
            }
            view.variant = .full
        }
    }
    let doc: [String: Any] = [
        "schema": 1,
        "tool": "crates/kui-app/tools/coretext-ref/render.swift",
        "conditions": conditions(missing: missing),
        "canvas_pt": [Int(canvasWidth), Int(height)],
        "pen_x_pt": Int(penX),
        "faces": available.map(faceFacts),
        "rows": rows.map { row -> [String: Any] in
            ["id": row.id, "face": row.face.id, "gated": row.face.gated, "kind": row.kind.rawValue,
             "size_pt": Double(row.size), "text": row.text, "baseline_pt": Int(row.baseline),
             "box_pt": row.box.map { Int($0) }]
        },
        "pictures": pictures,
        "readings": ["decorations": decorations, "emoji": emoji, "smoothing_default": smoothingDefault],
    ]
    let json = try! JSONSerialization.data(withJSONObject: doc,
                                          options: [.prettyPrinted, .sortedKeys, .withoutEscapingSlashes])
    try! json.write(to: out.appendingPathComponent("reference.json"))
    print("wrote \(pictures.count) pictures and reference.json to \(out.path)")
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

func emojiReading(_ p: Pixels, row: Row, scale: Int, pol: Polarity,
                  glyph: (pen: CGFloat, text: String, font: NSFont)) -> [String: Any]
{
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
    let pen = Double(glyph.pen) * Double(scale)
    let base = Int(row.baseline) * scale
    var reading: [String: Any] = [
        "row": row.id, "polarity": pol.id, "scale": scale, "text": glyph.text,
        "font": glyph.font.fontName, "font_size_pt": Double(glyph.font.pointSize),
        "pen_px": round4(pen), "baseline_px": base, "pixels": n,
    ]
    if n > 0 {
        // Ink box relative to the pen and the baseline (y down), device px.
        reading["box_px"] = [round4(Double(x0) - pen), y0 - base, round4(Double(x1) - pen), y1 - base]
        reading["drop_below_baseline_px"] = y1 - base
        reading["mean_srgb_of_non_background"] = [round4(sum.0 / Double(n)), round4(sum.1 / Double(n)), round4(sum.2 / Double(n))]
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

func conditions(missing: [String]) -> [String: Any] {
    let v = ProcessInfo.processInfo.operatingSystemVersion
    let smoothing = CFPreferencesCopyAppValue("AppleFontSmoothing" as CFString, kCFPreferencesAnyApplication)
    return [
        "macos_version": "\(v.majorVersion).\(v.minorVersion).\(v.patchVersion)",
        "macos_build": sysctl("kern.osversion"),
        // Absent (null) means smoothing on; 0 means off (System Settings'
        // "Use font smoothing when available" unchecked).
        "apple_font_smoothing": (smoothing as? NSNumber) ?? NSNull(),
        "text_system": "TextKit 1 (NSLayoutManager), lineFragmentPadding 0",
        "smoothing_arms": "on: the context as AppKit leaves it; off: setShouldSmoothFonts(false) in draw(_:)",
        "advisory_missing": missing,
        "hardware": sysctl("hw.model"),
        // Offscreen, a view has no window: AppKit's own pixel alignment
        // (TextKit's strokes) follows the main screen's scale. The window
        // validation compares the decorated rows too.
        "main_screen_backing_scale": Double(NSScreen.main?.backingScaleFactor ?? 0),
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
    for (index, screen) in NSScreen.screens.enumerated() {
        for pol in polarities {
            let view = MatrixView(rows: rows, polarity: pol, height: y)
            let frame = NSRect(x: screen.visibleFrame.minX + 40, y: screen.visibleFrame.maxY - 40 - y,
                               width: canvasWidth, height: y)
            let window = NSWindow(contentRect: frame, styleMask: [.borderless], backing: .buffered,
                                  defer: false, screen: screen)
            window.colorSpace = .sRGB
            window.isOpaque = true
            window.backgroundColor = color(pol.bg)
            window.contentView = view
            window.orderFrontRegardless()
            view.display()
            try? await Task.sleep(nanoseconds: 700_000_000)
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
            view.smoothing = "on"
            let offscreen = render(view, scale: scale)
            writePNG(offscreen.image, out.appendingPathComponent("offscreen-screen\(index)-\(pol.id)-\(scale)x.png"))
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
    let pass = worst <= 0.01
    let doc: [String: Any] = ["conditions": conditions(missing: []), "rows": results,
                              "worst_abs_ratio_minus_one": round4(worst), "pass": pass]
    let json = try! JSONSerialization.data(withJSONObject: doc, options: [.prettyPrinted, .sortedKeys])
    try! json.write(to: out.appendingPathComponent("validation.json"))
    print("validation: worst |window/offscreen - 1| = \(round4(worst)); \(pass ? "PASS" : "FAIL") (bar 0.01)")
    exit(pass ? 0 : 2)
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
    runRender(out: URL(fileURLWithPath: out))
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
    print("usage: render (render --out <dir> | preflight | validate --out <dir> [--request-access]) [--repo <root>]")
    exit(command == "help" ? 0 : 1)
}
