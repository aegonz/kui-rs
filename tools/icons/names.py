"""kui-icons' subset helper, run by subset.sh (python -I -B).

resolve UPSTREAM LIST OUT
    Reads LIST (tools/icons/list.txt), finds each name's code point through
    the upstream faces' ligature tables, checks that every weight agrees,
    and writes the code points to OUT, one per line, for pyftsubset's
    --unicodes-file.

emit UPSTREAM LIST CRATE
    Checks the three subsets in CRATE/fonts against the upstream faces (the
    listed code points exactly, no .notdef, the same outlines and metrics,
    no layout or colour table), writes CRATE/src/names.rs, and prints each
    subset's size and SHA-256 and names.rs's SHA-256. CRATE is the script's
    staging copy of the crate's generated files.
"""

import hashlib
import os
import re
import sys

from fontTools.ttLib import TTFont

# (weight, upstream file, the suffix the face's ligature names carry)
FACES = (
    ("regular", "Phosphor.ttf", ""),
    ("bold", "Phosphor-Bold.ttf", "-bold"),
    ("fill", "Phosphor-Fill.ttf", "-fill"),
)
COLOUR_TABLES = ("COLR", "CPAL", "sbix", "CBDT", "CBLC", "SVG ")
LAYOUT_TABLES = ("GSUB", "GPOS", "GDEF")
PRIVATE_USE = range(0xE000, 0xF900)
NAME = re.compile(r"[a-z]+(-[a-z]+)*\Z")
CODE = re.compile(r"U\+[0-9A-F]{4}\Z")


def fail(message):
    sys.exit(f"subset: {message}")


def read_list(path):
    """The list's (name, code point or None) pairs, in order."""
    entries, seen = [], set()
    with open(path, encoding="utf-8") as lines:
        for number, line in enumerate(lines, 1):
            fields = line.split("#", 1)[0].split()
            if not fields:
                continue
            where = f"{path}:{number}"
            name = fields[0]
            if not NAME.match(name):
                fail(f"{where}: {name!r} is not a Phosphor name")
            if name in seen:
                fail(f"{where}: {name} is listed twice")
            seen.add(name)
            code = None
            if len(fields) == 2:
                if not CODE.match(fields[1]):
                    fail(f"{where}: {fields[1]!r} is not a code point like U+E4F6")
                code = int(fields[1][2:], 16)
            elif len(fields) > 2:
                fail(f"{where}: a name and at most one code point")
            entries.append((name, code))
    if not entries or len(entries) > 0xFFFF:
        fail(f"{path}: {len(entries)} names (1 to 65535)")
    return entries


def ligature_names(font, suffix):
    """Each icon name the face's ligature table spells, with its code point."""
    cmap = font.getBestCmap()
    letters = {glyph: chr(code) for code, glyph in cmap.items() if code < 0x80}
    codes = {}
    for code, glyph in cmap.items():
        if code in PRIVATE_USE:
            codes.setdefault(glyph, []).append(code)
    names = {}
    for lookup in font["GSUB"].table.LookupList.Lookup:
        for table in lookup.SubTable:
            if table.LookupType == 7:
                table = table.ExtSubTable
            for first, ligatures in getattr(table, "ligatures", {}).items():
                for ligature in ligatures:
                    glyphs = [first, *ligature.Component]
                    if not all(glyph in letters for glyph in glyphs):
                        continue
                    name = "".join(letters[glyph] for glyph in glyphs)
                    if not name.endswith(suffix):
                        continue
                    found = codes.get(ligature.LigGlyph, [])
                    if len(found) == 1:
                        names[name[: len(name) - len(suffix)]] = found[0]
    return names


def metrics(font, label):
    """The face's (units per em, ascent, descent), after the checks the
    font library repeats at build: outlines only, and an em square that is
    the ascent-to-descent box."""
    colour = [table for table in COLOUR_TABLES if table in font]
    if colour:
        fail(f"{label} carries colour tables {colour}")
    if "glyf" not in font:
        fail(f"{label} has no TrueType outlines")
    upem, hhea = font["head"].unitsPerEm, font["hhea"]
    if hhea.ascent - hhea.descent != upem:
        fail(f"{label}: ascent {hhea.ascent} minus descent {hhea.descent} is not {upem}")
    return upem, hhea.ascent, hhea.descent


def upstream(directory):
    fonts = {}
    for weight, file, _ in FACES:
        fonts[weight] = TTFont(os.path.join(directory, file))
    if len({metrics(font, weight) for weight, font in fonts.items()}) != 1:
        fail("the upstream faces differ in units per em, ascent or descent")
    return fonts


def resolve(directory, list_path):
    """The list's (name, code point) pairs, each checked in every weight."""
    fonts = upstream(directory)
    names = {weight: ligature_names(fonts[weight], suffix) for weight, _, suffix in FACES}
    cmaps = {weight: font.getBestCmap() for weight, font in fonts.items()}
    resolved = []
    for name, code in read_list(list_path):
        found = {weight: names[weight].get(name) for weight in names}
        missing = [weight for weight, hit in found.items() if hit is None]
        if code is None:
            if missing:
                fail(f"{name}: no such icon in {', '.join(missing)}")
            if len(set(found.values())) != 1:
                fail(f"{name}: the weights give different code points {found}")
            code = found["regular"]
        else:
            if not missing:
                fail(f"{name}: every weight names it; drop its code point from the list")
            if len(missing) == len(found):
                fail(f"{name}: no weight names it; list only names the font spells")
            for weight, cmap in cmaps.items():
                if code not in cmap:
                    fail(f"{name}: U+{code:04X} is not in {weight}")
                if found[weight] not in (None, code):
                    fail(f"{name}: {weight} names it U+{found[weight]:04X}")
                other = [n for n, c in names[weight].items() if c == code and n != name]
                if other:
                    fail(f"{name}: U+{code:04X} is {other[0]} in {weight}")
        if code not in PRIVATE_USE:
            fail(f"{name}: U+{code:04X} is outside the private use area")
        resolved.append((name, code))
    codes = [code for _, code in resolved]
    if len(set(codes)) != len(codes):
        fail("two names share a code point")
    return resolved


def outline(font, glyph):
    data = font["glyf"][glyph]
    if data.numberOfContours == 0:
        return None
    coordinates, ends, flags = data.getCoordinates(font["glyf"])
    return list(coordinates), list(ends), list(flags)


def check_subset(path, source, codes):
    font = TTFont(path)
    if metrics(font, path) != metrics(source, "upstream"):
        fail(f"{path}: units per em, ascent or descent changed")
    layout = [table for table in LAYOUT_TABLES if table in font]
    if layout:
        fail(f"{path} keeps layout tables {layout}")
    cmap, source_cmap = font.getBestCmap(), source.getBestCmap()
    if set(cmap) != set(codes):
        fail(f"{path}: its code points are not the list's")
    notdef = font.getGlyphOrder()[0]
    for code in codes:
        glyph = cmap[code]
        if glyph == notdef or outline(font, glyph) is None:
            fail(f"{path}: U+{code:04X} has no outline")
        if outline(font, glyph) != outline(source, source_cmap[code]):
            fail(f"{path}: U+{code:04X}'s outline differs from upstream")
        if font["hmtx"][glyph] != source["hmtx"][source_cmap[code]]:
            fail(f"{path}: U+{code:04X}'s advance differs from upstream")


HEADER = """\
//! The icons of [`PHOSPHOR`](crate::PHOSPHOR), one constant each, and the
//! code point of each index, the same in every face.
//!
//! Generated by `tools/icons/subset.sh` from `tools/icons/list.txt`: edit
//! the list and run the script, never this file.

use kui_types::catalog::CatalogId;
use kui_types::icon::IconId;

/// Icon `index` of the set.
const fn icon(index: u16) -> IconId {
    IconId {
        set: CatalogId::ICONS,
        index,
    }
}
"""


def names_rs(resolved):
    out = [HEADER]
    for index, (name, code) in enumerate(resolved):
        const = name.upper().replace("-", "_")
        out.append(f"\n/// `{name}`, U+{code:04X}.\npub const {const}: IconId = icon({index});\n")
    out.append(f"\n/// Each icon's code point, by index.\npub(crate) static CODES: [u32; {len(resolved)}] = [\n")
    for name, code in resolved:
        out.append(f"    0x{code:04X}, // {name}\n")
    out.append("];\n")
    return "".join(out)


def emit(directory, list_path, crate):
    resolved = resolve(directory, list_path)
    fonts = upstream(directory)
    codes = [code for _, code in resolved]
    for weight, _, _ in FACES:
        path = os.path.join(crate, "fonts", f"phosphor-{weight}.ttf")
        check_subset(path, fonts[weight], codes)
    with open(os.path.join(crate, "src", "names.rs"), "w", encoding="utf-8") as out:
        out.write(names_rs(resolved))
    print(f"{len(resolved)} icons")
    for weight, _, _ in FACES:
        path = os.path.join(crate, "fonts", f"phosphor-{weight}.ttf")
        with open(path, "rb") as face:
            data = face.read()
        print(f"{weight}: {len(data)} bytes, sha256 {hashlib.sha256(data).hexdigest()}")
    with open(os.path.join(crate, "src", "names.rs"), "rb") as names:
        print(f"names.rs: sha256 {hashlib.sha256(names.read()).hexdigest()}")


def main(argv):
    if len(argv) == 4 and argv[0] == "resolve":
        with open(argv[3], "w", encoding="utf-8") as out:
            for name, code in resolve(argv[1], argv[2]):
                out.write(f"U+{code:04X}  # {name}\n")
    elif len(argv) == 4 and argv[0] == "emit":
        emit(argv[1], argv[2], argv[3])
    else:
        fail("usage: names.py resolve UPSTREAM LIST OUT | emit UPSTREAM LIST CRATE")


if __name__ == "__main__":
    main(sys.argv[1:])
