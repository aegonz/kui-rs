// Shared by every kind's shader. Built after kui_records::wgsl::PRELUDE_WGSL,
// which declares every struct, flag and binding: no shader here names a
// binding number (the `shaders_name_no_binding_numbers` gate checks it).

// The one indirection between an ordered draw's instance and its record:
// the order ring's entry at the instance (`vs_ordered`). A direct draw's
// instance is its record (`vs_direct`). Record indices stay below 2^24
// (store/mod.rs MAX_RECORDS): bit 31 of an entry is kept free for the wrap
// row of ring-retained scroll containers, and this function will mask it
// off when that lands.
fn fetch_index(instance: u32) -> u32 {
    return kui_order[instance];
}

// An order-ring entry that draws nothing: a spare slot an order list keeps
// so the encode can patch the list in place (encode/lists.rs SKIP). No
// record index reaches it (they stay below 2^24), and bit 31 stays free.
const KUI_SKIP: u32 = 0x40000000u;

// Whether an ordered draw's entry is a spare slot. Every kind's
// `vs_ordered` tests it before reading its slab, and returns a degenerate
// strip for it.
fn kui_skipped(index: u32) -> bool {
    return index == KUI_SKIP;
}

// Clips: every instance is clipped to its row's device box (`clip_box`), so
// a clip never splits a draw. The vertex stage drops a strip that lies more
// than a pixel outside the box and clamps an axis-aligned one to the box
// grown by a pixel; when the strip crosses the box, the fragment stage
// multiplies by the pixel's share inside it, read from the row. Neither
// step changes a pixel that has any share inside the box, and a row with
// no clip has a box no pixel leaves. A strip inside its box (nearly every
// one) passes no box to the fragment stage and pays one test there.

// A strip's clip row when it lies inside its box: none.
const KUI_NO_CLIP: u32 = 0xffffffffu;

// Whether a strip whose device box is `centre` ± `ext` lies more than a
// pixel outside `clip`: none of its pixels has a share inside it.
fn kui_clip_misses(centre: vec2<f32>, ext: vec2<f32>, clip: vec4<f32>) -> bool {
    return any(centre + ext < clip.xy - vec2(1.0)) || any(centre - ext > clip.zw + vec2(1.0));
}

// A vertex of an axis-aligned strip, clamped to `clip` grown by a pixel: the
// pixels it drops have centres a pixel or more outside the box.
fn kui_clip_clamp(p: vec2<f32>, clip: vec4<f32>) -> vec2<f32> {
    return clamp(p, clip.xy - vec2(1.0), clip.zw + vec2(1.0));
}

// The share of the pixel centred at `p` inside `clip`: exactly 1 for a pixel
// wholly inside it.
fn kui_clip_cover(p: vec2<f32>, clip: vec4<f32>) -> f32 {
    let k = vec2(1.0, 0.0);
    return kui_box_span(p.x, clip.x, clip.z, k) * kui_box_span(p.y, clip.y, clip.w, k);
}

// The row the fragment stage clips a strip to: `row`, or KUI_NO_CLIP when
// the strip's device box (`centre` ± `ext`) lies half a pixel or more
// inside `clip`, where every pixel it draws is wholly inside the box. No
// picture shows the half pixel today: each kind's strip reaches a device
// pixel past any pixel it shades, or (a snapped hard quad) ends on pixel
// edges. It keeps the rule exact for a strip that reaches less.
fn kui_clip_row(centre: vec2<f32>, ext: vec2<f32>, clip: vec4<f32>, row: u32) -> u32 {
    let inside = all(centre - ext >= clip.xy + vec2(0.5)) && all(centre + ext <= clip.zw - vec2(0.5));
    return select(row, KUI_NO_CLIP, inside);
}

// The share of the pixel centred at `p` inside its clip row's box: 1 with
// no clip row.
fn kui_clip_share(p: vec2<f32>, clip_row: u32) -> f32 {
    if clip_row == KUI_NO_CLIP {
        return 1.0;
    }
    return kui_clip_cover(p, kui_rows[clip_row].clip_box);
}

// sRGB-encoded to linear, the same curve as kui_types::srgb_to_linear.
fn kui_srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let low = c / 12.92;
    let high = pow((c + vec3(0.055)) / 1.055, vec3(2.4));
    return select(high, low, c <= vec3(0.040448237));
}

// A colour word as linear premultiplied RGBA: a literal straight-alpha sRGB8
// colour, or a palette slot scaled by its alpha multiplier.
fn kui_paint(word: u32, literal: bool) -> vec4<f32> {
    if literal {
        let c = unpack4x8unorm(word);
        return vec4(kui_srgb_to_linear(c.rgb) * c.a, c.a);
    }
    let alpha = f32((word >> PAINT_ALPHA_SHIFT) & 0xffu) / 255.0;
    return kui_palette[word & PAINT_SLOT_MASK].rgba * alpha;
}

// A local point in device pixels under its resolved row.
fn kui_to_device(row: RowResolved, p: vec2<f32>) -> vec2<f32> {
    return row.affine * vec3(p, 1.0);
}

// Snap a device position to the nearest pixel edge (halves round up).
fn kui_snap(p: vec2<f32>) -> vec2<f32> {
    return floor(p + vec2(0.5));
}

// Device pixels (origin top left, y down) to clip space.
fn kui_to_clip(p: vec2<f32>) -> vec4<f32> {
    let v = kui_globals.viewport;
    return vec4(p.x * 2.0 * v.z - 1.0, 1.0 - p.y * 2.0 * v.w, 0.0, 1.0);
}
