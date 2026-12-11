// Общие структуры, uniform-блок и функции слитого шумодава Adreno 740 (`FusedDenoiser`, сессия 08b).
//
// Объединяет в одном семействе шейдеров:
//   * HotPixels (8 соседей + статическая маска дефектов в SLM `s_cell[18][19]`),
//   * Anchored CR5 (`current_dn/current_flags` -> `anchor_update` -> `memory_in/count_in`),
//   * Spatial {Off | Bilateral 5×5 | ChromaOnlyHalfRes} -> {NormalizedMosaicPlane | CleanedCellImage RGBA16F}.
//
// Правила Adreno 740 соблюдены строго:
//   * нет локальных динамически индексируемых массивов;
//   * внутренний шаг 2D `shared`-массивов дополнен `+1` против конфликтов банков SLM;
//   * ветви пространственного режима и цели вывода разнесены по разным `.comp`-файлам.
#ifndef FUSED_DENOISE_COMMON_GLSL
#define FUSED_DENOISE_COMMON_GLSL

#extension GL_EXT_samplerless_texture_functions : require

#ifdef FUSED_NEEDS_PLANE_MEANING
#include "mosaic_plane_meaning.glsl"
#endif

const float FUSED_DN_SCALE = 1024.0;
const float FUSED_INV_DN_SCALE = 1.0 / 1024.0;
const float FUSED_MAX_ENCODABLE_COUNT = 64.0;
const uint FUSED_COUNT_MASK = 0x7fu;
const uint FUSED_SATURATION_BIT = 0x80u;
const float FUSED_LOG2E = 1.4426950408889634;

const uint FUSED_SAMPLER_NEAREST = 0u;
const uint FUSED_SAMPLER_BILINEAR = 1u;
const uint FUSED_SAMPLER_CATMULL_ROM = 2u;

// Uniform-блок слитого шумодава (std140, 18 строк × 16 байт = 288 байт).
// Зеркало Rust: `denoise_vulkan::fused::uniforms::FUSED_UNIFORM_BYTES`.
layout(set = 0, binding = FUSED_FRAME_BINDING, std140) uniform FusedFrame {
    // x, y — ширина/высота полезной области в отсчётах; z — is_restart (0/1); w — static_map_active (0/1).
    uvec4 extent_and_flags;
    // x — hot_enabled (0/1); y — write_frame_counts (0/1); z, w — смещение ячейкового образа в valid_area (пикс., чётное).
    uvec4 mode_flags;
    // x, y — целый сдвиг окна якоря (int битово в uint); z, w — cw, ch (активный размер в ячейках).
    uvec4 anchor_shift;
    // x, y — 1/tex_cw, 1/tex_ch (обратный размер текстуры-ёмкости); z — exposure_ratio (r); w — 1/r.
    vec4 inv_cell_and_exposure;
    // x — limit; y — sat_dn (sat * 1024); z — strength; w — strictness.
    vec4 temporal_params;
    // x — shadow_strictness_mult; y — shadow_level; z — saturation_linear; w — fresh_boost.
    vec4 shadow_and_sat;
    // Коэффициенты шума по 4 позициям ячейки 2×2: (0,0), (1,0), (0,1), (1,1).
    vec4 noise_shot;
    vec4 noise_read;
    // Гомография «якорь → текущий кадр» (строки 3×3, w = 0).
    vec4 anchor_to_frame_row0;
    vec4 anchor_to_frame_row1;
    vec4 anchor_to_frame_row2;
    // Гомография «текущий кадр → якорь» (строки 3×3, w = 0).
    vec4 frame_to_anchor_row0;
    vec4 frame_to_anchor_row1;
    vec4 frame_to_anchor_row2;
    // x — hot_sigma, y — cold_sigma, z — point_protect_sigma, w — 0.
    vec4 hot_thresholds;
    // x — luma_strength, y — chroma_strength, z — shadow_boost, w — shadow_level.
    vec4 spatial_a;
    // x — detail_preserve, y, z, w — 0.
    vec4 spatial_b;
    // Только для SoftRebase (extent_and_flags.z == 2): x, y — размер сетки, в которой лежит прежняя память, в ячейках
    // (при крене якоря равен текущему; при переносе между планами зума — размер ПРЕЖНЕЙ сетки); z — предел веса
    // накопления перенесённой памяти (кадры); w — 0.
    vec4 rebased_memory;
} fused_frame;

float fused_exp(float x) {
    return exp2(x * FUSED_LOG2E);
}

uint fused_encode_count_byte(float frames, bool saturated) {
    if (!(frames > 0.0)) {
        return 0u;
    }
    float clamped = clamp(frames, 1.0, FUSED_MAX_ENCODABLE_COUNT);
    uint code = uint(clamp(floor(2.0 * clamped - 0.5), 1.0, 127.0));
    return saturated ? (code | FUSED_SATURATION_BIT) : code;
}

float fused_decode_count_frames(uint byte_val) {
    uint code = byte_val & FUSED_COUNT_MASK;
    return (code == 0u) ? 0.0 : (0.5 + 0.5 * float(code));
}

bool fused_decode_count_saturated(uint byte_val) {
    return (byte_val & FUSED_COUNT_MASK) != 0u && (byte_val & FUSED_SATURATION_BIT) != 0u;
}

bool fused_anchor_project(vec4 row0, vec4 row1, vec4 row2, ivec2 cell, ivec2 cell_extent, out vec2 uv) {
    vec2 pt = vec2(cell) * 2.0 + vec2(1.0);
    float w = row2.x * pt.x + row2.y * pt.y + row2.z;
    if (!(w > 0.0)) {
        uv = vec2(-1.0);
        return false;
    }
    float mx = (row0.x * pt.x + row0.y * pt.y + row0.z) / w;
    float my = (row1.x * pt.x + row1.y * pt.y + row1.z) / w;
    uv = (vec2(mx, my) - vec2(1.0)) * 0.5;
    vec2 limit = vec2(cell_extent - ivec2(1));
    return uv.x >= 0.0 && uv.x <= limit.x && uv.y >= 0.0 && uv.y <= limit.y;
}

vec4 fused_sample_cr5(sampler2D tex, vec2 uv, ivec2 cell_extent, vec2 inv_cell_size) {
    vec2 base = floor(uv);
    vec2 f = uv - base;
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;
    vec2 w0 = 0.5 * (-f3 + 2.0 * f2 - f);
    vec2 w1 = 0.5 * (3.0 * f3 - 5.0 * f2 + 2.0);
    vec2 w2 = 0.5 * (-3.0 * f3 + 4.0 * f2 + f);
    vec2 w3 = 0.5 * (f3 - f2);
    vec2 w12 = w1 + w2;
    vec2 off12 = w2 / w12;
    vec2 min_tc = vec2(0.5) * inv_cell_size;
    vec2 max_tc = (vec2(cell_extent) - vec2(0.5)) * inv_cell_size;
    vec2 tc0 = clamp((base - 0.5) * inv_cell_size, min_tc, max_tc);
    vec2 tc12 = clamp((base + off12 + 0.5) * inv_cell_size, min_tc, max_tc);
    vec2 tc3 = clamp((base + 2.5) * inv_cell_size, min_tc, max_tc);
    float wt = w12.x * w0.y;
    float wl = w0.x * w12.y;
    float wm = w12.x * w12.y;
    float wr = w3.x * w12.y;
    float wb = w12.x * w3.y;
    vec4 acc = wt * textureLod(tex, vec2(tc12.x, tc0.y), 0.0)
             + wl * textureLod(tex, vec2(tc0.x, tc12.y), 0.0)
             + wm * textureLod(tex, vec2(tc12.x, tc12.y), 0.0)
             + wr * textureLod(tex, vec2(tc3.x, tc12.y), 0.0)
             + wb * textureLod(tex, vec2(tc12.x, tc3.y), 0.0);
    return acc / (wt + wl + wm + wr + wb);
}

vec4 fused_anchor_sample(sampler2D tex, vec2 uv, ivec2 cell_extent, vec2 inv_cell_size, uint sampler_mode) {
    if (sampler_mode == FUSED_SAMPLER_NEAREST) {
        ivec2 p = clamp(ivec2(floor(uv + vec2(0.5))), ivec2(0), cell_extent - ivec2(1));
        return texelFetch(tex, p, 0);
    }
    if (sampler_mode == FUSED_SAMPLER_BILINEAR) {
        vec2 min_tc = vec2(0.5) * inv_cell_size;
        vec2 max_tc = (vec2(cell_extent) - vec2(0.5)) * inv_cell_size;
        return textureLod(tex, clamp((uv + vec2(0.5)) * inv_cell_size, min_tc, max_tc), 0.0);
    }
    return fused_sample_cr5(tex, uv, cell_extent, inv_cell_size);
}

#ifdef FUSED_NEEDS_PLANE_MEANING
struct FusedCellGains {
    vec4 gains;
    float clip_level;
};

FusedCellGains fused_cell_gains_and_clip_centre(uvec2 cell) {
    uvec2 origin = fused_frame.mode_flags.zw + cell * 2u;
    vec4 map_gains = vec4(1.0);
    bool shaded = lens_shading_enabled();
    if (shaded) {
        map_gains = lens_shading_gains(
            lens_shading_axis_cell_centre_x(origin.x),
            lens_shading_axis_cell_centre_y(origin.y));
    }
    uint c00 = plane_sample_color(origin);
    uint c10 = plane_sample_color(origin + uvec2(1u, 0u));
    uint c01 = plane_sample_color(origin + uvec2(0u, 1u));
    uint c11 = plane_sample_color(origin + uvec2(1u, 1u));
    float s00 = shaded ? map_gains[lens_shading_map_channel(c00, origin.y)] : 1.0;
    float s10 = shaded ? map_gains[lens_shading_map_channel(c10, origin.y)] : 1.0;
    float s01 = shaded ? map_gains[lens_shading_map_channel(c01, origin.y + 1u)] : 1.0;
    float s11 = shaded ? map_gains[lens_shading_map_channel(c11, origin.y + 1u)] : 1.0;
    precise float g00 = s00 * plane_meaning.white_and_gains[1u + c00];
    precise float g10 = s10 * plane_meaning.white_and_gains[1u + c10];
    precise float g01 = s01 * plane_meaning.white_and_gains[1u + c01];
    precise float g11 = s11 * plane_meaning.white_and_gains[1u + c11];
    float clip_level = (plane_meaning.layout_and_policy.y == PLANE_CLIP_UNIFORM)
        ? plane_meaning.uniform_clip.x
        : lens_shading_white_level(map_gains, plane_meaning.white_and_gains.yzw);
    return FusedCellGains(vec4(g00, g10, g01, g11), clip_level);
}

FusedCellGains fused_exact_cell_gains_and_clip(uvec2 cell) {
#ifdef FUSED_FORCE_CELL_CENTRE
    return fused_cell_gains_and_clip_centre(cell);
#else
    if (plane_meaning.layout_and_policy.z != 0u) {
        return fused_cell_gains_and_clip_centre(cell);
    }
    uvec2 origin = cell * 2u;
    vec4 gains = vec4(1.0);
    for (uint p = 0u; p < 4u; ++p) {
        float gp = plane_sample_gain(origin + uvec2(p & 1u, p >> 1u));
        if (p == 0u) {
            gains.x = gp;
        } else if (p == 1u) {
            gains.y = gp;
        } else if (p == 2u) {
            gains.z = gp;
        } else {
            gains.w = gp;
        }
    }
    float clip_level = plane_clip_level(origin);
    return FusedCellGains(gains, clip_level);
#endif
}
#endif

// --- HotPixels в общей памяти SLM `s_cell[18][19]` (добавляется в шейдерах Прохода 1) ---
#define FHP_SWAP(u, v) { float lo = min(u, v); float hi = max(u, v); u = lo; v = hi; }

float fhp_median8(float a0, float a1, float a2, float a3, float a4, float a5, float a6, float a7) {
    FHP_SWAP(a0, a1); FHP_SWAP(a2, a3); FHP_SWAP(a4, a5); FHP_SWAP(a6, a7);
    FHP_SWAP(a0, a2); FHP_SWAP(a1, a3); FHP_SWAP(a4, a6); FHP_SWAP(a5, a7);
    FHP_SWAP(a1, a2); FHP_SWAP(a5, a6);
    FHP_SWAP(a0, a4); FHP_SWAP(a1, a5); FHP_SWAP(a2, a6); FHP_SWAP(a3, a7);
    FHP_SWAP(a2, a4); FHP_SWAP(a3, a5);
    FHP_SWAP(a1, a2); FHP_SWAP(a3, a4); FHP_SWAP(a5, a6);
    return 0.25 * (a2 + a3 + a4 + a5);
}

float fhp_sigma(float shot, float read, float gain, float val) {
    float var = gain * shot * max(val, 0.0) + gain * gain * read;
    return sqrt(max(var, 0.0));
}

bool fhp_axis_supported(
    float shot,
    float read,
    float gain,
    float in0,
    float in1,
    float out0,
    float out1,
    float out2,
    float out3,
    bool is_hot,
    float protect_sigma
) {
    if (is_hot) {
        float in_max = max(in0, in1);
        float out_max = max(max(out0, out1), max(out2, out3));
        return in_max > out_max + protect_sigma * fhp_sigma(shot, read, gain, out_max);
    } else {
        float in_min = min(in0, in1);
        float out_min = min(min(out0, out1), min(out2, out3));
        return in_min < out_min - protect_sigma * fhp_sigma(shot, read, gain, out_min);
    }
}

bool fhp_diag_supported(
    float shot,
    float read,
    float gain,
    float d0,
    float d1,
    float d2,
    float d3,
    bool is_hot,
    float protect_sigma
) {
    FHP_SWAP(d0, d1); FHP_SWAP(d2, d3);
    FHP_SWAP(d0, d2); FHP_SWAP(d1, d3);
    FHP_SWAP(d1, d2);
    if (is_hot) {
        return (d2 > d0 + protect_sigma * fhp_sigma(shot, read, gain, d0))
            || (d3 > d2 + (protect_sigma + 0.5) * fhp_sigma(shot, read, gain, d2));
    } else {
        return (d1 < d3 - protect_sigma * fhp_sigma(shot, read, gain, d3))
            || (d0 < d1 - (protect_sigma + 0.5) * fhp_sigma(shot, read, gain, d1));
    }
}

float fhp_vec4_at(vec4 v, uint pos_idx) {
    float r0 = ((pos_idx & 1u) == 0u) ? v.x : v.y;
    float r1 = ((pos_idx & 1u) == 0u) ? v.z : v.w;
    return ((pos_idx & 2u) == 0u) ? r0 : r1;
}

uint fhp_clamp_same_parity(uint coord, int delta, uint limit) {
    int target = int(coord) + delta;
    int max_valid = int(limit) - 1;
    if (target < 0) {
        return uint(min(int(coord) - delta, max_valid));
    }
    if (target > max_valid) {
        return uint(max(int(coord) - delta, 0));
    }
    return uint(target);
}

#endif
