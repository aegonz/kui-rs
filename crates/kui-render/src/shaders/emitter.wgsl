// Closed-form overlay-band emitters (KindId::Emitter): Burst (up to 64
// deterministic instanced particles with drag + gravity, disc or spark) and
// Ring (expanding anti-aliased stroke ripple).
//
// Prepended with kui_records::wgsl::EMITTER_PRELUDE_WGSL, which declares all
// structs, flags, and bindings: no binding numbers appear in this file.

const EMITTER_NO_CLIP: u32 = 0xffffffffu;
const EMITTER_KIND_BURST: u32 = 0u;
const EMITTER_KIND_RING: u32 = 1u;
const EMITTER_CURVE_EASE_OUT: u32 = 1u;
const EMITTER_CURVE_EASE_IN_OUT: u32 = 2u;
const EMITTER_CURVE_EASE_IN: u32 = 3u;
const EMITTER_MODE_DISC: u32 = 0u;
const EMITTER_MODE_SPARK: u32 = 1u;
const EMITTER_MODE_RING: u32 = 2u;
const EMITTER_MIN_AMBIENT_PERIOD_MS: u32 = 50u;
const SPARK_MIN_LEN_SCALE: f32 = 2.5;
const SPARK_VEL_LEN_SCALE: f32 = 0.015;
const SPARK_MAX_LEN_SCALE: f32 = 5.0;
const SPARK_THICK_SCALE: f32 = 0.45;
const SPARK_MIN_HALF_THICK_PX: f32 = 0.5;

struct EmitterOut {
    @builtin(position) position: vec4<f32>,
    // Linear premultiplied palette colour scaled by alpha, fade, and row opacity.
    @location(0) @interpolate(flat) color: vec4<f32>,
    // Disc: (cx, cy, radius, 0); Spark: (cx, cy, half_thick, 0); Ring: (cx, cy, radius, half_w).
    @location(1) @interpolate(flat) geom: vec4<f32>,
    // Spark: (dir.x, dir.y, half_len, 0).
    @location(2) @interpolate(flat) dir_len: vec4<f32>,
    // 0 = Disc, 1 = Spark, 2 = Ring.
    @location(3) @interpolate(flat) mode: u32,
    // Non-zero for additive blending (outputs alpha = 0 under premultiplied blend).
    @location(4) @interpolate(flat) additive: u32,
    // Clip row index when bounding quad crosses the row's clip box, else EMITTER_NO_CLIP.
    @location(5) @interpolate(flat) clip_row: u32,
}

fn emitter_nothing() -> EmitterOut {
    var out: EmitterOut;
    out.position = vec4(2.0, 2.0, 0.0, 1.0);
    return out;
}

fn emitter_to_device(row: RowResolved, p: vec2<f32>) -> vec2<f32> {
    return row.affine * vec3(p, 1.0);
}

fn emitter_to_clip(p: vec2<f32>) -> vec4<f32> {
    let v = kui_globals.viewport;
    return vec4(p.x * 2.0 * v.z - 1.0, 1.0 - p.y * 2.0 * v.w, 0.0, 1.0);
}

fn emitter_clip_misses(centre: vec2<f32>, ext: vec2<f32>, clip: vec4<f32>) -> bool {
    return any(centre + ext < clip.xy - vec2(1.0)) || any(centre - ext > clip.zw + vec2(1.0));
}

fn emitter_clip_row(centre: vec2<f32>, ext: vec2<f32>, clip: vec4<f32>, row: u32) -> u32 {
    let inside = all(centre - ext >= clip.xy + vec2(0.5)) && all(centre + ext <= clip.zw - vec2(0.5));
    return select(row, EMITTER_NO_CLIP, inside);
}

fn emitter_clip_share(p: vec2<f32>, clip_row: u32) -> f32 {
    if clip_row == EMITTER_NO_CLIP {
        return 1.0;
    }
    let clip = kui_rows[clip_row].clip_box;
    let sx = clamp(min(clip.z, p.x + 0.5) - max(clip.x, p.x - 0.5), 0.0, 1.0);
    let sy = clamp(min(clip.w, p.y + 0.5) - max(clip.y, p.y - 0.5), 0.0, 1.0);
    return sx * sy;
}

// Deterministic 32-bit hash for burst particles.
fn emitter_hash(seed: u32, idx: u32, ch: u32) -> u32 {
    var x = seed ^ (idx * 0x9e3779b1u) ^ (ch * 0x85ebca77u);
    x = (x ^ (x >> 16u)) * 0x7feb352du;
    x = (x ^ (x >> 15u)) * 0x846ca68bu;
    return x ^ (x >> 16u);
}

fn emitter_hash01(seed: u32, idx: u32, ch: u32) -> f32 {
    return f32(emitter_hash(seed, idx, ch) >> 8u) * (1.0 / 16777216.0);
}

fn emitter_curve(code: u32, u: f32) -> f32 {
    let x = clamp(u, 0.0, 1.0);
    switch code {
        case EMITTER_CURVE_EASE_OUT: {
            let inv = 1.0 - x;
            return 1.0 - inv * inv * inv;
        }
        case EMITTER_CURVE_EASE_IN_OUT: {
            return x * x * (3.0 - 2.0 * x);
        }
        case EMITTER_CURVE_EASE_IN: {
            return x * x * x;
        }
        default: {
            return x;
        }
    }
}

// Exact unsigned 64-bit age `(planned_ns - start_ns)` converted to seconds.
// Returns negative when `planned_ns < start_ns`. CPU rebases ambient emitters
// every 60 s so `d_hi <= 15` for every live emitter (no global f32 clock wrap).
fn emitter_age_s(start: vec2<u32>) -> f32 {
    let p = kui_emitter_time.planned_ns;
    if p.y < start.y || (p.y == start.y && p.x < start.x) {
        return -1.0;
    }
    let borrow = select(0u, 1u, p.x < start.x);
    let d_lo = p.x - start.x;
    let d_hi = p.y - start.y - borrow;
    return f32(d_hi) * 4.2949673 + f32(d_lo) * 1.0e-9;
}

@vertex
fn vs_emitter(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> EmitterOut {
    let rec_idx = instance >> 6u;
    let particle_idx = instance & 63u;
    let em = kui_emitters[rec_idx];
    let kind = (em.flags & EMITTER_KIND_MASK) >> EMITTER_KIND_SHIFT;
    if kind > EMITTER_KIND_RING {
        return emitter_nothing();
    }
    let count = (em.timing >> 16u) & 0x7fu;
    if kind == EMITTER_KIND_BURST && particle_idx >= count {
        return emitter_nothing();
    }
    if kind == EMITTER_KIND_RING && particle_idx > 0u {
        return emitter_nothing();
    }

    let age_s = emitter_age_s(em.start_ns);
    if age_s < 0.0 {
        return emitter_nothing();
    }
    // A one-shot's life, or a loop's period, in ms (EmitterRec::timing).
    let low_ms = em.timing & 0xffffu;
    var t_s: f32;
    var u: f32;
    // Only an explicit loop (EMITTER_LOOP) cycles, every `low_ms` (0: 1 s);
    // a zero life without the bit has expired (age_s >= 0.0 below draws
    // nothing).
    if (em.timing & EMITTER_LOOP) != 0u {
        let period = select(1.0, f32(low_ms) / 1000.0, low_ms >= EMITTER_MIN_AMBIENT_PERIOD_MS);
        let phase = select(0.0, emitter_hash01(em.seed, particle_idx, 2u), kind == EMITTER_KIND_BURST);
        u = fract(age_s / period + phase);
        t_s = u * period;
    } else {
        let life_s = f32(low_ms) * 0.001;
        if age_s >= life_s {
            return emitter_nothing();
        }
        t_s = age_s;
        u = clamp(age_s / life_s, 0.0, 1.0);
    }

    let row = kui_rows[em.row];
    let fade_code = (em.flags & EMITTER_FADE_MASK) >> EMITTER_FADE_SHIFT;
    let fade_mul = 1.0 - emitter_curve(fade_code, u);
    let alpha_mul = f32((em.timing >> 24u) & 0xffu) / 255.0;
    // Palette slot ONLY — emitters never read literal colours.
    let palette_slot = (em.flags & EMITTER_PALETTE_MASK) >> EMITTER_PALETTE_SHIFT;
    let color = kui_palette[palette_slot].rgba * (alpha_mul * fade_mul * row.opacity);
    if color.a <= 0.0 && max(max(color.r, color.g), color.b) <= 0.0 {
        return emitter_nothing();
    }

    let scale_dev = 0.5 * (length(row.affine[0]) + length(row.affine[1]));
    if !(scale_dev > 0.0) {
        return emitter_nothing();
    }
    let m = mat2x2(row.affine[0], row.affine[1]);

    var centre: vec2<f32>;
    var ext: vec2<f32>;
    var geom: vec4<f32>;
    var dir_len = vec4(1.0, 0.0, 0.0, 0.0);
    var mode: u32;

    if kind == EMITTER_KIND_BURST {
        let angle = em.p0.z + (emitter_hash01(em.seed, particle_idx, 0u) - 0.5) * em.p0.w;
        let speed = mix(em.p0.x, em.p0.y, emitter_hash01(em.seed, particle_idx, 1u));
        let v0 = vec2(cos(angle), sin(angle)) * speed;
        let gravity = em.p1.x;
        let drag = max(em.p1.y, 0.0);
        var decay = 1.0;
        var travel = t_s;
        if drag > 1.0e-4 {
            decay = exp(-drag * t_s);
            travel = (1.0 - decay) / drag;
        }
        let local_pos = em.anchor + v0 * travel + vec2(0.0, 0.5 * gravity * t_s * t_s);
        let local_vel = v0 * decay + vec2(0.0, gravity * t_s);
        centre = emitter_to_device(row, local_pos);
        let radius_dev = max(mix(em.p1.z, em.p1.w, u) * scale_dev * 0.5, 0.0);
        if radius_dev <= 0.0 {
            return emitter_nothing();
        }
        if (em.flags & EMITTER_SPARK) != 0u {
            mode = EMITTER_MODE_SPARK;
            var vel_dev = m * local_vel;
            if dot(vel_dev, vel_dev) < 1.0e-4 {
                vel_dev = m * v0;
            }
            let vel_len = length(vel_dev);
            let dir = select(vec2(1.0, 0.0), vel_dev / max(vel_len, 1.0e-5), vel_len > 1.0e-4);
            let half_len = max(
                radius_dev * SPARK_MIN_LEN_SCALE,
                min(vel_len * SPARK_VEL_LEN_SCALE, radius_dev * SPARK_MAX_LEN_SCALE),
            );
            let half_thick = max(radius_dev * SPARK_THICK_SCALE, SPARK_MIN_HALF_THICK_PX);
            let reach = abs(dir) * half_len + vec2(half_thick + 1.0);
            ext = reach;
            geom = vec4(centre, half_thick, 0.0);
            dir_len = vec4(dir, half_len, 0.0);
        } else {
            mode = EMITTER_MODE_DISC;
            ext = vec2(radius_dev + 1.0);
            geom = vec4(centre, radius_dev, 0.0);
        }
    } else {
        mode = EMITTER_MODE_RING;
        let ease_code = (em.flags & EMITTER_EASE_MASK) >> EMITTER_EASE_SHIFT;
        let r_local = mix(em.p0.x, em.p0.y, emitter_curve(ease_code, u));
        let w_local = mix(em.p0.z, em.p0.w, u);
        let r_dev = max(r_local * scale_dev, 0.0);
        let half_w_dev = max(w_local * scale_dev * 0.5, 0.0);
        if half_w_dev <= 0.0 {
            return emitter_nothing();
        }
        centre = emitter_to_device(row, em.anchor);
        ext = vec2(r_dev + half_w_dev + 1.0);
        geom = vec4(centre, r_dev, half_w_dev);
    }

    if emitter_clip_misses(centre, ext, row.clip_box) {
        return emitter_nothing();
    }
    let clip_row = emitter_clip_row(centre, ext, row.clip_box, em.row);

    let corner = vec2(
        select(-ext.x, ext.x, (vertex & 1u) != 0u),
        select(-ext.y, ext.y, (vertex & 2u) != 0u),
    );
    var out: EmitterOut;
    out.position = emitter_to_clip(centre + corner);
    out.color = color;
    out.geom = geom;
    out.dir_len = dir_len;
    out.mode = mode;
    out.additive = select(0u, 1u, (em.flags & EMITTER_ADD) != 0u);
    out.clip_row = clip_row;
    return out;
}

@fragment
fn fs_emitter(in: EmitterOut) -> @location(0) vec4<f32> {
    let p = in.position.xy;
    var d: f32;
    if in.mode == EMITTER_MODE_DISC {
        d = in.geom.z - length(p - in.geom.xy);
    } else if in.mode == EMITTER_MODE_SPARK {
        let q = p - in.geom.xy;
        let dir = in.dir_len.xy;
        let proj = clamp(dot(q, dir), -in.dir_len.z, in.dir_len.z);
        d = in.geom.z - length(q - dir * proj);
    } else {
        d = in.geom.w - abs(length(p - in.geom.xy) - in.geom.z);
    }
    let cov = clamp(0.5 + d, 0.0, 1.0) * emitter_clip_share(p, in.clip_row);
    if cov <= 0.0 {
        discard;
    }
    let rgb = in.color.rgb * cov;
    let a = select(in.color.a * cov, 0.0, in.additive != 0u);
    return vec4(rgb, a);
}
