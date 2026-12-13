// Проход 1b: поиск редких горячих/холодных/битых пикселей поверх `RGBA16F` DN без SLM и без барьеров.
// Общий для RAW- и плоскостного путей (`PerSample` и `CellCentre` через `fused_exact_cell_gains_and_clip`).
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;

#define FUSED_FRAME_BINDING 4
#define FUSED_NEEDS_PLANE_MEANING
#define PLANE_MEANING_BINDING 5
#define LENS_SHADING_MAP_BINDING 6
#include "fused_common.glsl"
#ifdef SHADER_SUMMARY_BINDING
// Сводка (flight-recorder 04): близнец `*_summary.comp` считает решения прохода по зонам кадра.
#include "fused_hot_summary.glsl"
#endif

layout(set = 0, binding = 0) uniform texture2D dn_in_tex;
layout(set = 0, binding = 1) uniform utexture2D flags_in_tex;

layout(set = 0, binding = 2, std430) readonly buffer StaticDefectMask {
    uint words[];
} defect_mask;

struct HotPatchEntry {
    uvec4 cell_and_flags;
    vec4 dn;
};

layout(set = 0, binding = 3, std430) buffer HotPatchList {
    uint count;
    uint _pad0;
    uint _pad1;
    uint _pad2;
    HotPatchEntry entries[];
} hot_patches;

const uint MAX_HOT_PATCHES = 65536u;

float fhp_dn_sample(uint sx, uint sy) {
    vec4 c = texelFetch(dn_in_tex, ivec2(int(sx >> 1u), int(sy >> 1u)), 0);
    uint pos = ((sy & 1u) << 1u) | (sx & 1u);
    return fhp_vec4_at(c, pos);
}

bool fhp_dn_is_clipped(uint sx, uint sy) {
    uint fl = texelFetch(flags_in_tex, ivec2(int(sx >> 1u), int(sy >> 1u)), 0).r;
    uint pos = ((sy & 1u) << 1u) | (sx & 1u);
    return ((fl >> (4u + pos)) & 1u) != 0u;
}

bool fhp_is_static_raw(uint x, uint y, uint width) {
    if (fused_frame.extent_and_flags.w == 0u) {
        return false;
    }
    uint idx = y * width + x;
    return ((defect_mask.words[idx >> 5u] >> (idx & 31u)) & 1u) != 0u;
}

float fhp_process_dn_pixel(uint x, uint y, uint width, uint height) {
    float p = fhp_dn_sample(x, y);
    uint xm2 = fhp_clamp_same_parity(x, -2, width);
    uint xp2 = fhp_clamp_same_parity(x, 2, width);
    uint ym2 = fhp_clamp_same_parity(y, -2, height);
    uint yp2 = fhp_clamp_same_parity(y, 2, height);

    float n0 = fhp_dn_sample(xm2, ym2);
    float n1 = fhp_dn_sample(x,   ym2);
    float n2 = fhp_dn_sample(xp2, ym2);
    float n3 = fhp_dn_sample(xm2, y);
    float n4 = fhp_dn_sample(xp2, y);
    float n5 = fhp_dn_sample(xm2, yp2);
    float n6 = fhp_dn_sample(x,   yp2);
    float n7 = fhp_dn_sample(xp2, yp2);

    bool replace = fhp_is_static_raw(x, y, width);
#ifdef SHADER_SUMMARY_BINDING
    if (replace) {
        fhp_obs.static_px += 1u;
    }
#endif
    if (!replace) {
        float n_min = min(min(min(n0, n1), min(n2, n3)), min(min(n4, n5), min(n6, n7)));
        float n_max = max(max(max(n0, n1), max(n2, n3)), max(max(n4, n5), max(n6, n7)));

        uint pos = (y & 1u) * 2u + (x & 1u);
        float shot_dn = FUSED_DN_SCALE * fhp_vec4_at(fused_frame.noise_shot, pos);
        float read_dn = (FUSED_DN_SCALE * FUSED_DN_SCALE) * fhp_vec4_at(fused_frame.noise_read, pos);

        bool is_hot = p > n_max + fused_frame.hot_thresholds.x * fhp_sigma(shot_dn, read_dn, 1.0, n_max);
        bool is_cold = p < n_min - fused_frame.hot_thresholds.y * fhp_sigma(shot_dn, read_dn, 1.0, n_min);
#ifdef SHADER_SUMMARY_BINDING
        if (is_hot) {
            fhp_obs.hot_px += 1u;
        }
        if (is_cold) {
            fhp_obs.cold_px += 1u;
        }
#endif
        if (is_hot || is_cold) {
            uint xm1 = fhp_clamp_same_parity(x, -1, width);
            uint xp1 = fhp_clamp_same_parity(x, 1, width);
            uint ym1 = fhp_clamp_same_parity(y, -1, height);
            uint yp1 = fhp_clamp_same_parity(y, 1, height);

            bool keep = false;
            if (is_hot && fhp_dn_is_clipped(x, y)) {
                keep = fhp_dn_is_clipped(xm1, y)
                    || fhp_dn_is_clipped(xp1, y)
                    || fhp_dn_is_clipped(x, ym1)
                    || fhp_dn_is_clipped(x, yp1);
            }

            float protect = fused_frame.hot_thresholds.z;
            if (!keep) {
                uint h_pos = (y & 1u) * 2u + (xm1 & 1u);
                keep = fhp_axis_supported(
                    FUSED_DN_SCALE * fhp_vec4_at(fused_frame.noise_shot, h_pos),
                    (FUSED_DN_SCALE * FUSED_DN_SCALE) * fhp_vec4_at(fused_frame.noise_read, h_pos),
                    1.0,
                    fhp_dn_sample(xm1, y),
                    fhp_dn_sample(xp1, y),
                    fhp_dn_sample(xm1, ym2),
                    fhp_dn_sample(xp1, ym2),
                    fhp_dn_sample(xm1, yp2),
                    fhp_dn_sample(xp1, yp2),
                    is_hot, protect);
            }
            if (!keep) {
                uint v_pos = (ym1 & 1u) * 2u + (x & 1u);
                keep = fhp_axis_supported(
                    FUSED_DN_SCALE * fhp_vec4_at(fused_frame.noise_shot, v_pos),
                    (FUSED_DN_SCALE * FUSED_DN_SCALE) * fhp_vec4_at(fused_frame.noise_read, v_pos),
                    1.0,
                    fhp_dn_sample(x, ym1),
                    fhp_dn_sample(x, yp1),
                    fhp_dn_sample(xm2, ym1),
                    fhp_dn_sample(xp2, ym1),
                    fhp_dn_sample(xm2, yp1),
                    fhp_dn_sample(xp2, yp1),
                    is_hot, protect);
            }
            if (!keep) {
                uint d_pos = (ym1 & 1u) * 2u + (xm1 & 1u);
                keep = fhp_diag_supported(
                    FUSED_DN_SCALE * fhp_vec4_at(fused_frame.noise_shot, d_pos),
                    (FUSED_DN_SCALE * FUSED_DN_SCALE) * fhp_vec4_at(fused_frame.noise_read, d_pos),
                    1.0,
                    fhp_dn_sample(xm1, ym1),
                    fhp_dn_sample(xp1, ym1),
                    fhp_dn_sample(xm1, yp1),
                    fhp_dn_sample(xp1, yp1),
                    is_hot, protect);
            }
#ifdef SHADER_SUMMARY_BINDING
            if (keep) {
                fhp_obs.kept_px += 1u;
            }
#endif
            replace = !keep;
        }
    }
#ifdef SHADER_SUMMARY_BINDING
    if (replace) {
        fhp_obs.replaced_px += 1u;
    }
#endif
    return replace ? fhp_median8(n0, n1, n2, n3, n4, n5, n6, n7) : p;
}

#ifdef SHADER_SUMMARY_BINDING
// Тело прохода вынесено из `main`, чтобы его ранние `return` не обходили `shader_summary_group_end()`: в `barrier()`
// внутри него обязана дойти КАЖДАЯ нить группы. Обычный вариант собирается тем же `void main()`, что и до сводки.
void fused_hot_detect_body() {
#else
void main() {
#endif
    uint width = fused_frame.extent_and_flags.x;
    uint height = fused_frame.extent_and_flags.y;
    uint cw = width >> 1u;
    uint ch = height >> 1u;

    uvec2 cell = gl_GlobalInvocationID.xy;
    if (cell.x >= cw || cell.y >= ch) {
        return;
    }

#ifdef FUSED_USE_FP16
    f16vec4 center_dn_h = f16vec4(texelFetch(dn_in_tex, ivec2(cell), 0));
    vec4 center_dn = vec4(center_dn_h);
#else
    vec4 center_dn = texelFetch(dn_in_tex, ivec2(cell), 0);
#endif
    uint suspect_mask = 0xfu;

    if (fused_frame.extent_and_flags.w == 0u && cw >= 2u && ch >= 2u) {
        int cx = int(cell.x);
        int cy = int(cell.y);
        int mx = (cell.x == 0u) ? 1 : (cx - 1);
        int px = (cell.x + 1u == cw) ? (cx - 1) : (cx + 1);
        int my = (cell.y == 0u) ? 1 : (cy - 1);
        int py = (cell.y + 1u == ch) ? (cy - 1) : (cy + 1);

#ifdef FUSED_USE_FP16
        f16vec4 nb = f16vec4(texelFetch(dn_in_tex, ivec2(mx, my), 0));
        f16vec4 n_min_h = nb;
        f16vec4 n_max_h = nb;
        #define FHP_DN_MM(CX, CY) \
            nb = f16vec4(texelFetch(dn_in_tex, ivec2(CX, CY), 0)); \
            n_min_h = min(n_min_h, nb); \
            n_max_h = max(n_max_h, nb);
#else
        vec4 nb = texelFetch(dn_in_tex, ivec2(mx, my), 0);
        vec4 n_min_h = nb;
        vec4 n_max_h = nb;
        #define FHP_DN_MM(CX, CY) \
            nb = texelFetch(dn_in_tex, ivec2(CX, CY), 0); \
            n_min_h = min(n_min_h, nb); \
            n_max_h = max(n_max_h, nb);
#endif
        FHP_DN_MM(cx, my);
        FHP_DN_MM(px, my);
        FHP_DN_MM(mx, cy);
        FHP_DN_MM(px, cy);
        FHP_DN_MM(mx, py);
        FHP_DN_MM(cx, py);
        FHP_DN_MM(px, py);
        #undef FHP_DN_MM

        vec4 n_min = vec4(n_min_h);
        vec4 n_max = vec4(n_max_h);
        vec4 d_hi = center_dn - n_max;
        vec4 d_lo = n_min - center_dn;
        if (all(lessThanEqual(d_hi, vec4(0.0))) && all(lessThanEqual(d_lo, vec4(0.0)))) {
            return;
        }
        vec4 gs = FUSED_DN_SCALE * fused_frame.noise_shot;
        vec4 g2r = (FUSED_DN_SCALE * FUSED_DN_SCALE) * fused_frame.noise_read;
        vec4 var_max = max(gs * max(n_max, vec4(0.0)) + g2r, vec4(0.0));
        vec4 var_min = max(gs * max(n_min, vec4(0.0)) + g2r, vec4(0.0));
        float th_hot2 = fused_frame.hot_thresholds.x * fused_frame.hot_thresholds.x;
        float th_cold2 = fused_frame.hot_thresholds.y * fused_frame.hot_thresholds.y;

        suspect_mask = 0u;
        if ((d_hi.x > 0.0 && d_hi.x * d_hi.x > th_hot2 * var_max.x)
            || (d_lo.x > 0.0 && d_lo.x * d_lo.x > th_cold2 * var_min.x)) {
            suspect_mask |= 1u;
        }
        if ((d_hi.y > 0.0 && d_hi.y * d_hi.y > th_hot2 * var_max.y)
            || (d_lo.y > 0.0 && d_lo.y * d_lo.y > th_cold2 * var_min.y)) {
            suspect_mask |= 2u;
        }
        if ((d_hi.z > 0.0 && d_hi.z * d_hi.z > th_hot2 * var_max.z)
            || (d_lo.z > 0.0 && d_lo.z * d_lo.z > th_cold2 * var_min.z)) {
            suspect_mask |= 4u;
        }
        if ((d_hi.w > 0.0 && d_hi.w * d_hi.w > th_hot2 * var_max.w)
            || (d_lo.w > 0.0 && d_lo.w * d_lo.w > th_cold2 * var_min.w)) {
            suspect_mask |= 8u;
        }
        if (suspect_mask == 0u) {
            return;
        }
    }

#ifdef SHADER_SUMMARY_BINDING
    // Сюда доходят только ячейки с подозрением (без карты дефектов ячейки без подозрений вышли выше).
    fhp_obs.suspect_px = bitCount(suspect_mask);
#endif
    vec4 out_dn = center_dn;
    for (uint k = 0u; k < 4u; ++k) {
        if ((suspect_mask & (1u << k)) == 0u) {
            continue;
        }
        uint px_coord = (cell.x << 1u) | (k & 1u);
        uint py_coord = (cell.y << 1u) | (k >> 1u);
        float fixed_dn = fhp_process_dn_pixel(px_coord, py_coord, width, height);
        if (k == 0u) {
            out_dn.x = fixed_dn;
        } else if (k == 1u) {
            out_dn.y = fixed_dn;
        } else if (k == 2u) {
            out_dn.z = fixed_dn;
        } else {
            out_dn.w = fixed_dn;
        }
    }

    if (!any(notEqual(out_dn, center_dn))) {
        return;
    }

    FusedCellGains gc = fused_exact_cell_gains_and_clip(cell);
    vec4 linear = out_dn * FUSED_INV_DN_SCALE;
    vec4 v = linear * gc.gains;
    float sat = fused_frame.shadow_and_sat.z;

    uint clipped_bits = 0u;
    if (v.x >= gc.clip_level) clipped_bits |= 16u;
    if (v.y >= gc.clip_level) clipped_bits |= 32u;
    if (v.z >= gc.clip_level) clipped_bits |= 64u;
    if (v.w >= gc.clip_level) clipped_bits |= 128u;

    uint untrusted_bits = 0u;
    if ((clipped_bits & 16u) != 0u || linear.x >= sat) untrusted_bits |= 1u;
    if ((clipped_bits & 32u) != 0u || linear.y >= sat) untrusted_bits |= 2u;
    if ((clipped_bits & 64u) != 0u || linear.z >= sat) untrusted_bits |= 4u;
    if ((clipped_bits & 128u) != 0u || linear.w >= sat) untrusted_bits |= 8u;

    uint new_flags = untrusted_bits | clipped_bits;
    uint new_count = fused_encode_count_byte(1.0, untrusted_bits == 0xfu);

    uint idx = atomicAdd(hot_patches.count, 1u);
#ifdef SHADER_SUMMARY_BINDING
    if (idx < MAX_HOT_PATCHES) {
        fhp_obs.patched_cells = 1u;
    } else {
        fhp_obs.overflow_cells = 1u;
    }
#endif
    if (idx < MAX_HOT_PATCHES) {
        hot_patches.entries[idx].cell_and_flags = uvec4(cell.x, cell.y, new_flags, new_count);
        hot_patches.entries[idx].dn = out_dn;
    }
}

#ifdef SHADER_SUMMARY_BINDING
void main() {
    shader_summary_group_begin();
    fused_hot_detect_body();
    fhp_summary_flush();
    shader_summary_group_end();
}
#endif
