#!/usr/bin/env bash
# Regenerates kui-icons' Phosphor subsets and src/names.rs from list.txt.
#
#   tools/icons/subset.sh [--check] UPSTREAM
#
# UPSTREAM is a directory holding the three faces and the licence of the
# npm package @phosphor-icons/web 2.1.2: Phosphor.ttf, Phosphor-Bold.ttf,
# Phosphor-Fill.ttf and LICENSE. The script refuses any whose SHA-256 is
# not pinned below. It needs rustfmt and fontTools 4.69.1, whose
# pyftsubset made the committed subsets: the Python in $PYTHON, or else
# tools/icons/.venv (python3 -m venv tools/icons/.venv, then install
# fonttools==4.69.1 into it; git ignores the venv, but the repository's
# checks read the working tree, so delete it before running them). Python
# runs isolated (-I) and writes no bytecode (-B). The output is committed,
# so a build needs neither Python nor the network.
#
# It makes and checks every file in a scratch folder first, then writes
# crates/kui-icons/fonts/phosphor-{regular,bold,fill}.ttf,
# crates/kui-icons/src/names.rs and crates/kui-icons/LICENSE-phosphor.txt,
# and prints each subset's size and SHA-256 and names.rs's SHA-256: pin
# those in crates/kui-icons/tests/subsets.rs. With --check it writes
# nothing, and fails unless the committed files equal what it made.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/../.." && pwd)
crate="$root/crates/kui-icons"
check=0
[ "${1:-}" = --check ] && { check=1; shift; }
[ $# -eq 1 ] && [ -d "$1" ] || { echo "usage: $0 [--check] UPSTREAM" >&2; exit 2; }
up=$(cd "$1" && pwd)

# @phosphor-icons/web 2.1.2.
pins="06b91e022b7ee899a63efced879392a74f0bacbda54e4467e9f663220d173a10  Phosphor.ttf
10a0a1cb4f8156a420f9f84cf34c4e9871e58ed2ddea1f6a8079ad07243a7fb2  Phosphor-Bold.ttf
a53f5d2630cab5e3b7536ecb9d69d71519a2190298c22b1f8d770dd37bc2940a  Phosphor-Fill.ttf
687fbe52d0eb5c2353eca27a4037e889145ee0b584d3b1abf67581c4a4a4e47c  LICENSE"
(cd "$up" && printf '%s\n' "$pins" | shasum -a 256 -c --quiet -) ||
    { echo "subset: $up does not hold the pinned @phosphor-icons/web 2.1.2 files" >&2; exit 1; }

py=${PYTHON:-$here/.venv/bin/python}
version=$("$py" -I -B -c 'import fontTools; print(fontTools.version)' 2> /dev/null || true)
[ "$version" = 4.69.1 ] ||
    { echo "subset: $py has fontTools ${version:-none}; the subsets are made with 4.69.1" >&2; exit 1; }

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
stage="$tmp/kui-icons"
mkdir -p "$stage/fonts" "$stage/src"
"$py" -I -B "$here/names.py" resolve "$up" "$here/list.txt" "$tmp/codes.txt"
for face in regular:Phosphor.ttf bold:Phosphor-Bold.ttf fill:Phosphor-Fill.ttf; do
    # The listed code points only; no ligatures, hints or glyph names; the
    # name table's English records kept (they carry the licence's name).
    "$py" -I -B -m fontTools.subset "$up/${face#*:}" \
        --unicodes-file="$tmp/codes.txt" --no-ignore-missing-unicodes \
        --layout-features= --drop-tables+=GSUB,GPOS,GDEF --no-hinting \
        --output-file="$stage/fonts/phosphor-${face%%:*}.ttf"
done
cp "$up/LICENSE" "$stage/LICENSE-phosphor.txt"
"$py" -I -B "$here/names.py" emit "$up" "$here/list.txt" "$stage"
rustfmt --edition 2024 --check "$stage/src/names.rs"

made="fonts/phosphor-regular.ttf fonts/phosphor-bold.ttf fonts/phosphor-fill.ttf src/names.rs
    LICENSE-phosphor.txt"
if [ $check -eq 1 ]; then
    for file in $made; do
        cmp -s "$stage/$file" "$crate/$file" ||
            { echo "subset: crates/kui-icons/$file differs from what the script makes" >&2; exit 1; }
    done
    echo "subset: the committed files are the script's output"
else
    mkdir -p "$crate/fonts" "$crate/src"
    for file in $made; do cp "$stage/$file" "$crate/$file"; done
fi
