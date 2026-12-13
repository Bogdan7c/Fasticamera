// Проход 2 слитого шумодава (`anchor_update`, только кадры Fold):
// * вся математика `cur_dn`/`hist_dn`/`z`/`rho`/`weight`/`folded_dn` строго в highp f32 (точный паритет у `sat_dn`);
// * общая память `uvec2 s_z_half[16][17]` через `packHalf2x16` (быстрее нативного `f16vec4` на Adreno 740).
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;
layout(constant_id = 2) const uint TEMPORAL_SAMPLER = 2u;

#define FUSED_FRAME_BINDING 6
#include "fused_common.glsl"
#include "temporal_falloff.glsl"
#ifdef SHADER_SUMMARY_BINDING
// Сводка (flight-recorder 04): близнец `*_summary.comp` считает итоги складывания по зонам якоря.
#include "fused_temporal_summary.glsl"
#endif

layout(set = 0, binding = 0) uniform sampler2D memory_in_tex;
layout(set = 0, binding = 1) uniform utexture2D count_in_tex;
layout(set = 0, binding = 2) uniform sampler2D current_dn_tex;
layout(set = 0, binding = 3) uniform usampler2D current_flags_tex;
layout(set = 0, binding = 4, rgba16f) uniform writeonly image2D memory_out;
layout(set = 0, binding = 5, r8ui) uniform writeonly uimage2D count_out;

shared uvec2 s_z_half[16][17];
shared uint s_state[16][17];

uint fused_flags_footprint_gather(vec2 uv, ivec2 cell_extent, vec2 inv_cell_size) {
    if (TEMPORAL_SAMPLER == FUSED_SAMPLER_NEAREST) {
        ivec2 p = clamp(ivec2(floor(uv + vec2(0.5))), ivec2(0), cell_extent - ivec2(1));
        return texelFetch(current_flags_tex, p, 0).r & 0xfu;
    }
    ivec2 b = ivec2(floor(uv));
    vec2 f = uv - vec2(b);
    if (b.x < 0 || b.y < 0 || b.x + 1 >= cell_extent.x || b.y + 1 >= cell_extent.y) {
        ivec2 p00 = clamp(b, ivec2(0), cell_extent - ivec2(1));
        uint mask = texelFetch(current_flags_tex, p00, 0).r;
        if (f.x > 1e-6) {
            mask |= texelFetch(current_flags_tex, clamp(b + ivec2(1, 0), ivec2(0), cell_extent - ivec2(1)), 0).r;
        }
        if (f.y > 1e-6) {
            mask |= texelFetch(current_flags_tex, clamp(b + ivec2(0, 1), ivec2(0), cell_extent - ivec2(1)), 0).r;
        }
        if (f.x > 1e-6 && f.y > 1e-6) {
            mask |= texelFetch(current_flags_tex, clamp(b + ivec2(1, 1), ivec2(0), cell_extent - ivec2(1)), 0).r;
        }
        return mask & 0xfu;
    }
    uvec4 g = textureGather(current_flags_tex, (vec2(b) + vec2(1.0)) * inv_cell_size, 0);
    uint mask = g.w;
    if (f.x > 1e-6) {
        mask |= g.z;
    }
    if (f.y > 1e-6) {
        mask |= g.x;
    }
    if (f.x > 1e-6 && f.y > 1e-6) {
        mask |= g.y;
    }
    return mask & 0xfu;
}

#ifdef SHADER_SUMMARY_BINDING
// Тело прохода вынесено из `main`, чтобы его ранние `return` (в том числе нитей гало) не обходили
// `shader_summary_group_end()` с его `barrier()`: туда обязана дойти КАЖДАЯ нить группы. Обычный вариант собирается тем же
// `void main()`, что и до сводки.
void fused_anchor_update_body() {
#else
void main() {
#endif
    ivec2 cell_extent = ivec2(fused_frame.anchor_shift.zw);
    ivec2 shift_cells = ivec2(int(fused_frame.anchor_shift.x), int(fused_frame.anchor_shift.y));

    uvec2 local_id = gl_LocalInvocationID.xy;
    ivec2 tile_origin = ivec2(gl_WorkGroupID.xy) * 14;
    ivec2 raw_cell = tile_origin + ivec2(local_id) - ivec2(1, 1);

    // Режим кадра: 0 = Fold (в окне старого якоря), 1 = Restart/FallbackReset, 2 = SoftRebase (в окне текущего кадра).
    uint mode = fused_frame.extent_and_flags.z;
    // Динамический откат GPU-совмещения (FallbackReset): обновляет опору текущим кадром со счётом 1.0,
    // чтобы не копить привидение при провале картинки и высоком гиро-допуске.
    if (mode == 1u) {
        if (local_id.x == 0u || local_id.x == 15u || local_id.y == 0u || local_id.y == 15u) {
            return;
        }
        if (raw_cell.x < 0 || raw_cell.y < 0 || raw_cell.x >= cell_extent.x || raw_cell.y >= cell_extent.y) {
            return;
        }
#ifdef SHADER_SUMMARY_BINDING
        tsum_class = TSUM_RESTART_CELLS;
#endif
        vec4 cur_dn0 = texelFetch(current_dn_tex, raw_cell, 0);
        uint cflags = texelFetch(current_flags_tex, raw_cell, 0).r & 0xfu;
        float sat_dn0 = fused_frame.temporal_params.y;
        bool all_sat0 =
            ((cflags & 1u) != 0u || cur_dn0.x >= sat_dn0) &&
            ((cflags & 2u) != 0u || cur_dn0.y >= sat_dn0) &&
            ((cflags & 4u) != 0u || cur_dn0.z >= sat_dn0) &&
            ((cflags & 8u) != 0u || cur_dn0.w >= sat_dn0);
        imageStore(memory_out, raw_cell, cur_dn0);
        imageStore(count_out, raw_cell, uvec4(fused_encode_count_byte(1.0, all_sat0), 0u, 0u, 0u));
        return;
    }

    ivec2 cell = clamp(raw_cell, ivec2(0), cell_extent - ivec2(1));

    vec4 cur_dn = vec4(0.0);
    uint cur_flags = 0u;
    bool has_current = false;
    vec4 old_mem_dn = vec4(0.0);
    float old_count = 0.0;
    bool old_sat = false;

    if (mode == 2u) {
        // SoftRebase (решение A1): текущий кадр становится новой сеткой якоря; старую память
        // перепроецируем через CR5 по `frame_to_anchor` и ограничиваем её вес `old_count <= rebased_memory.z`.
        // Прежняя память может лежать в сетке другого размера (перенос между планами зума): границы чтения памяти — её
        // собственный размер `rebased_memory.xy`, а не размер текущего кадра.
        has_current = true;
        cur_dn = texelFetch(current_dn_tex, cell, 0);
        cur_flags = texelFetch(current_flags_tex, cell, 0).r & 0xfu;

        ivec2 old_extent = ivec2(fused_frame.rebased_memory.xy);
        vec2 old_uv;
        bool in_prev = fused_anchor_project(
            fused_frame.frame_to_anchor_row0,
            fused_frame.frame_to_anchor_row1,
            fused_frame.frame_to_anchor_row2,
            cell,
            old_extent,
            old_uv);
        if (in_prev) {
            ivec2 nearest_old = clamp(ivec2(floor(old_uv + vec2(0.5))), ivec2(0), old_extent - ivec2(1));
            uint cbyte = texelFetch(count_in_tex, nearest_old, 0).r;
            old_count = min(fused_decode_count_frames(cbyte), fused_frame.rebased_memory.z);
            old_sat = fused_decode_count_saturated(cbyte);
            if (old_count > 0.0 && !old_sat) {
                old_mem_dn = fused_anchor_sample(
                    memory_in_tex,
                    old_uv,
                    old_extent,
                    fused_frame.inv_cell_and_exposure.xy,
                    TEMPORAL_SAMPLER);
            }
        }
    } else {
        vec2 cur_uv;
        has_current = fused_anchor_project(
            fused_frame.anchor_to_frame_row0,
            fused_frame.anchor_to_frame_row1,
            fused_frame.anchor_to_frame_row2,
            cell,
            cell_extent,
            cur_uv);
        if (has_current) {
            cur_dn = fused_anchor_sample(
                current_dn_tex,
                cur_uv,
                cell_extent,
                fused_frame.inv_cell_and_exposure.xy,
                TEMPORAL_SAMPLER);
            cur_flags = fused_flags_footprint_gather(cur_uv, cell_extent, fused_frame.inv_cell_and_exposure.xy);
        }

        ivec2 prev_cell = cell + shift_cells;
        bool in_prev = prev_cell.x >= 0 && prev_cell.y >= 0
            && prev_cell.x < cell_extent.x && prev_cell.y < cell_extent.y;
        if (in_prev) {
            uint cbyte = texelFetch(count_in_tex, prev_cell, 0).r;
            old_count = fused_decode_count_frames(cbyte);
            if (old_count > 0.0) {
                old_mem_dn = texelFetch(memory_in_tex, prev_cell, 0);
                old_sat = fused_decode_count_saturated(cbyte);
            }
        }
    }

    float ratio = fused_frame.inv_cell_and_exposure.z;
    float inv_ratio = fused_frame.inv_cell_and_exposure.w;
    // При SoftRebase новая память хранится в экспозиции текущего кадра (без деления на прежний exposure_ratio).
    float store_scale = (mode == 2u) ? 1.0 : inv_ratio;
    float sat_dn = fused_frame.temporal_params.y;

    uint trusted_mask = 0u;
    bool unexplained = false;
    vec4 hist_dn = vec4(0.0);
    vec4 z = vec4(0.0);

    if (has_current && old_count > 0.0 && !old_sat) {
        hist_dn = old_mem_dn * ratio;
        if ((cur_flags & 1u) == 0u && hist_dn.x < sat_dn) trusted_mask |= 1u;
        if ((cur_flags & 2u) == 0u && hist_dn.y < sat_dn) trusted_mask |= 2u;
        if ((cur_flags & 4u) == 0u && hist_dn.z < sat_dn) trusted_mask |= 4u;
        if ((cur_flags & 8u) == 0u && hist_dn.w < sat_dn) trusted_mask |= 8u;
        if (trusted_mask != 0u) {
            float inv_n = 1.0 / old_count;
            vec4 var_dn = (FUSED_DN_SCALE * fused_frame.noise_shot) * max(hist_dn, vec4(0.0))
                        + (FUSED_DN_SCALE * FUSED_DN_SCALE) * fused_frame.noise_read;
            vec4 denom = var_dn * (1.0 + inv_n);
            vec4 inv_sd = inversesqrt(max(denom, vec4(1e-30)));
            vec4 diff = cur_dn - hist_dn;
            if ((trusted_mask & 1u) != 0u) {
                if (denom.x > 0.0) z.x = diff.x * inv_sd.x; else if (diff.x != 0.0) unexplained = true;
            }
            if ((trusted_mask & 2u) != 0u) {
                if (denom.y > 0.0) z.y = diff.y * inv_sd.y; else if (diff.y != 0.0) unexplained = true;
            }
            if ((trusted_mask & 4u) != 0u) {
                if (denom.z > 0.0) z.z = diff.z * inv_sd.z; else if (diff.z != 0.0) unexplained = true;
            }
            if ((trusted_mask & 8u) != 0u) {
                if (denom.w > 0.0) z.w = diff.w * inv_sd.w; else if (diff.w != 0.0) unexplained = true;
            }
        }
    }

    vec4 z_clamped = clamp(z, vec4(-64.0), vec4(64.0));
    s_z_half[local_id.y][local_id.x] = uvec2(packHalf2x16(z_clamped.xy), packHalf2x16(z_clamped.zw));
    s_state[local_id.y][local_id.x] = trusted_mask | (unexplained ? 16u : 0u);
    barrier();

    if (local_id.x == 0u || local_id.x == 15u || local_id.y == 0u || local_id.y == 15u) {
        return;
    }
    if (raw_cell.x < 0 || raw_cell.y < 0 || raw_cell.x >= cell_extent.x || raw_cell.y >= cell_extent.y) {
        return;
    }

#ifdef SHADER_SUMMARY_BINDING
    // С этой точки нить — внутренняя нить плитки внутри кадра: она отвечает за свою ячейку якоря.
    tsum_class = TSUM_OUT_OF_FRAME_CELLS;
#endif
    if (!has_current) {
        imageStore(memory_out, raw_cell, old_count > 0.0 ? old_mem_dn : vec4(0.0));
        imageStore(count_out, raw_cell, uvec4(fused_encode_count_byte(old_count, old_sat), 0u, 0u, 0u));
        return;
    }

    if (trusted_mask == 0u) {
#ifdef SHADER_SUMMARY_BINDING
        // Нет доверенных отсчётов: либо истории ещё нет, либо она (или кадр) пересвечена.
        tsum_class = (old_count > 0.0) ? TSUM_SATURATED_CELLS : TSUM_NO_HISTORY_CELLS;
#endif
        bool all_sat =
            ((cur_flags & 1u) != 0u || cur_dn.x >= sat_dn) &&
            ((cur_flags & 2u) != 0u || cur_dn.y >= sat_dn) &&
            ((cur_flags & 4u) != 0u || cur_dn.z >= sat_dn) &&
            ((cur_flags & 8u) != 0u || cur_dn.w >= sat_dn);
        imageStore(memory_out, raw_cell, cur_dn * store_scale);
        imageStore(count_out, raw_cell, uvec4(fused_encode_count_byte(1.0, all_sat), 0u, 0u, 0u));
        return;
    }

    vec4 ch_mask = vec4(
        float((trusted_mask & 1u) != 0u),
        float((trusted_mask & 2u) != 0u),
        float((trusted_mask & 4u) != 0u),
        float((trusted_mask & 8u) != 0u));
    float inv_ch_count = 1.0 / max(ch_mask.x + ch_mask.y + ch_mask.z + ch_mask.w, 1.0);
    float d2_cell = dot(z * z, ch_mask) * inv_ch_count;

    uint lx = local_id.x;
    uint ly = local_id.y;
    uint st;
    uint st_or = unexplained ? 16u : 0u;

    vec4 sum_z = vec4(0.0);
    vec4 nb_cnt = vec4(0.0);
    uvec2 zp;
    // При `trusted_mask == 0` в SLM лежит `(0, 0)` и `s_state == 0`, поэтому безветвевое сложение точно.
    #define FUSED_ACCUM_NB(Y, X) \
        st = s_state[Y][X]; \
        zp = s_z_half[Y][X]; \
        sum_z += vec4(unpackHalf2x16(zp.x), unpackHalf2x16(zp.y)); \
        nb_cnt += vec4(float(st & 1u), float((st >> 1u) & 1u), float((st >> 2u) & 1u), float((st >> 3u) & 1u)); \
        st_or |= st;

    FUSED_ACCUM_NB(ly - 1u, lx - 1u);
    FUSED_ACCUM_NB(ly - 1u, lx     );
    FUSED_ACCUM_NB(ly - 1u, lx + 1u);
    FUSED_ACCUM_NB(ly     , lx - 1u);
    FUSED_ACCUM_NB(ly     , lx     );
    FUSED_ACCUM_NB(ly     , lx + 1u);
    FUSED_ACCUM_NB(ly + 1u, lx - 1u);
    FUSED_ACCUM_NB(ly + 1u, lx     );
    FUSED_ACCUM_NB(ly + 1u, lx + 1u);
    #undef FUSED_ACCUM_NB
    bool any_unexplained = (st_or & 16u) != 0u;
    vec4 patch_terms = (sum_z * sum_z) / max(nb_cnt, vec4(1.0));
    float d2_patch = dot(patch_terms, ch_mask) * inv_ch_count;
    float d2 = max(d2_cell, d2_patch);

    float rho = 0.0;
    if (!any_unexplained) {
        float mean_linear = dot(hist_dn, ch_mask) * (inv_ch_count * FUSED_INV_DN_SCALE);
        float brightness = clamp(mean_linear / fused_frame.shadow_and_sat.y, 0.0, 1.0);
        float eff_strictness = fused_frame.temporal_params.w * mix(fused_frame.shadow_and_sat.x, 1.0, brightness);
        rho = temporal_reliability(d2, eff_strictness);
    }

    float limit = fused_frame.temporal_params.x;
    float strength = fused_frame.temporal_params.z;
    float n_next = min(old_count + 1.0, limit);
    float weight = rho * strength * (n_next - 1.0) / n_next;
#ifdef SHADER_SUMMARY_BINDING
    if (any_unexplained) {
        tsum_class = TSUM_UNEXPLAINED_CELLS;
    } else if (rho >= 1.0) {
        tsum_class = TSUM_FULL_TRUST_CELLS;
    } else if (rho > 0.0) {
        tsum_class = TSUM_PARTIAL_TRUST_CELLS;
    } else {
        tsum_class = TSUM_REJECTED_CELLS;
    }
    tsum_weight_q1023 = uint(clamp(weight, 0.0, 1.0) * 1023.0 + 0.5);
    if (rho > 0.0) {
        tsum_d2_q64 = uint(min(d2, TSUM_ACCEPTED_D2_CAP) * TSUM_D2_SCALE + 0.5);
    }
#endif
    float new_count = min(1.0 / (1.0 - weight), limit);
    vec4 folded_dn = mix(cur_dn, hist_dn, ch_mask * weight);
    bool all_sat =
        ((cur_flags & 1u) != 0u || folded_dn.x >= sat_dn) &&
        ((cur_flags & 2u) != 0u || folded_dn.y >= sat_dn) &&
        ((cur_flags & 4u) != 0u || folded_dn.z >= sat_dn) &&
        ((cur_flags & 8u) != 0u || folded_dn.w >= sat_dn);

    imageStore(memory_out, raw_cell, folded_dn * store_scale);
    imageStore(count_out, raw_cell, uvec4(fused_encode_count_byte(new_count, all_sat), 0u, 0u, 0u));
}

#ifdef SHADER_SUMMARY_BINDING
void main() {
    shader_summary_group_begin();
    fused_anchor_update_body();
    // Режим — тот, что шейдер читал из uniform-блока (его мог пропатчить GPU-решатель после записи CPU).
    tsum_flush(fused_frame.extent_and_flags.z);
    shader_summary_group_end();
}
#endif
