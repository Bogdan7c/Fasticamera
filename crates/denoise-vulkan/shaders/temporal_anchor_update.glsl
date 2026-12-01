// Проход 2 опорной памяти (`update`): обновление памяти в окне якоря без чтения карты виньетирования.
//
// * Старая память читается ровно по целому сдвигу `(ax + shift_x, ay + shift_y)` через `texelFetch`
//   (ноль рекурсивной передискретизации!).
// * Текущий кадр читается по `anchor_to_frame` через аппаратный TMU (`CR5`/`Bilinear`/`Nearest`).
// * Продуктовая версия (`!TEMPORAL_ANCHOR_NO_PATCH3X3`): группа 16×16 ячеек, 14×14 внутренняя плитка
//   вывода + общая память `shared` для 3×3-знаковой суммы нормированных остатков `z`.
// * Опыт абляции (`TEMPORAL_ANCHOR_NO_PATCH3X3`): группа 32×2 без `shared`, проверка только по своей
//   ячейке — измеряет точную цену 3×3-окна на Adreno 740.
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;
layout(constant_id = 2) const uint TEMPORAL_SAMPLER = 2u;

#define TEMPORAL_ANCHOR_FRAME_BINDING 6
#include "temporal_anchor_common.glsl"
#include "temporal_falloff.glsl"

layout(set = 0, binding = 0) uniform texture2D memory_in_tex;
layout(set = 0, binding = 1) uniform utexture2D count_in_tex;
layout(set = 0, binding = 2) uniform sampler2D current_dn_tex;
layout(set = 0, binding = 3) uniform utexture2D current_flags_tex;
layout(set = 0, binding = 4, rgba16f) uniform writeonly image2D memory_out;
layout(set = 0, binding = 5, r8ui) uniform writeonly uimage2D count_out;

#ifndef TEMPORAL_ANCHOR_NO_PATCH3X3
shared vec4 s_z[16][16];
// биты 0..3 = trusted_mask каналов ячейки, бит 4 = unexplained
shared uint s_state[16][16];
#endif

void main() {
    ivec2 cell_extent = ivec2(anchor_frame.extent_and_shift.xy >> 1u);
    ivec2 shift_cells = ivec2(int(anchor_frame.extent_and_shift.z), int(anchor_frame.extent_and_shift.w));

#ifdef TEMPORAL_ANCHOR_NO_PATCH3X3
    ivec2 raw_cell = ivec2(gl_GlobalInvocationID.xy);
    if (raw_cell.x >= cell_extent.x || raw_cell.y >= cell_extent.y) {
        return;
    }
    ivec2 cell = raw_cell;
#else
    uvec2 local_id = gl_LocalInvocationID.xy;
    ivec2 tile_origin = ivec2(gl_WorkGroupID.xy) * 14;
    ivec2 raw_cell = tile_origin + ivec2(local_id) - ivec2(1, 1);
    ivec2 cell = clamp(raw_cell, ivec2(0), cell_extent - ivec2(1));
#endif

    // 1. Читаем текущий кадр в точке `anchor_to_frame(cell)`.
    vec2 cur_uv;
    bool has_current = temporal_anchor_project(
        anchor_frame.anchor_to_frame_row0,
        anchor_frame.anchor_to_frame_row1,
        anchor_frame.anchor_to_frame_row2,
        cell,
        cell_extent,
        cur_uv);
    vec4 cur_dn = vec4(0.0);
    uint cur_flags = 0u;
    if (has_current) {
        cur_dn = temporal_anchor_sample(
            current_dn_tex,
            cur_uv,
            cell_extent,
            anchor_frame.inv_cell_and_exposure.xy,
            TEMPORAL_SAMPLER);
        cur_flags = temporal_anchor_flags_footprint(
            current_flags_tex,
            cur_uv,
            cell_extent,
            TEMPORAL_SAMPLER) & 0xfu;
    }

    // 2. Читаем старую опорную память по целому сдвигу `(cell + shift_cells)`.
    ivec2 prev_cell = cell + shift_cells;
    bool in_prev = prev_cell.x >= 0 && prev_cell.y >= 0
        && prev_cell.x < cell_extent.x && prev_cell.y < cell_extent.y;
    vec4 old_mem_dn = vec4(0.0);
    float old_count = 0.0;
    bool old_sat = false;
    if (in_prev) {
        uint cbyte = texelFetch(count_in_tex, prev_cell, 0).r;
        old_count = temporal_decode_count_frames(cbyte);
        if (old_count > 0.0) {
            old_mem_dn = texelFetch(memory_in_tex, prev_cell, 0);
            old_sat = temporal_decode_count_saturated(cbyte);
        }
    }

    float ratio = anchor_frame.inv_cell_and_exposure.z;
    float inv_ratio = anchor_frame.inv_cell_and_exposure.w;
    float sat_dn = anchor_frame.params.y;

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
            vec4 var_dn = (TEMPORAL_DN_SCALE * anchor_frame.noise_shot) * max(hist_dn, vec4(0.0))
                        + (TEMPORAL_DN_SCALE * TEMPORAL_DN_SCALE) * anchor_frame.noise_read;
            vec4 denom = var_dn * (1.0 + inv_n);
            vec4 diff = cur_dn - hist_dn;
            if ((trusted_mask & 1u) != 0u) {
                if (denom.x > 0.0) z.x = diff.x / sqrt(denom.x); else if (diff.x != 0.0) unexplained = true;
            }
            if ((trusted_mask & 2u) != 0u) {
                if (denom.y > 0.0) z.y = diff.y / sqrt(denom.y); else if (diff.y != 0.0) unexplained = true;
            }
            if ((trusted_mask & 4u) != 0u) {
                if (denom.z > 0.0) z.z = diff.z / sqrt(denom.z); else if (diff.z != 0.0) unexplained = true;
            }
            if ((trusted_mask & 8u) != 0u) {
                if (denom.w > 0.0) z.w = diff.w / sqrt(denom.w); else if (diff.w != 0.0) unexplained = true;
            }
        }
    }

#ifndef TEMPORAL_ANCHOR_NO_PATCH3X3
    s_z[local_id.y][local_id.x] = z;
    s_state[local_id.y][local_id.x] = trusted_mask | (unexplained ? 16u : 0u);
    barrier();

    // Выход пишут только внутренние 14×14 нитей в пределах кадра.
    if (local_id.x == 0u || local_id.x == 15u || local_id.y == 0u || local_id.y == 15u) {
        return;
    }
    if (raw_cell.x < 0 || raw_cell.y < 0 || raw_cell.x >= cell_extent.x || raw_cell.y >= cell_extent.y) {
        return;
    }
#endif

    if (!has_current) {
        // Ячейка якоря за краем текущего кадра: сохраняем прежнюю память или пусто.
        imageStore(memory_out, raw_cell, old_count > 0.0 ? old_mem_dn : vec4(0.0));
        imageStore(count_out, raw_cell, uvec4(temporal_encode_count_byte(old_count, old_sat), 0u, 0u, 0u));
        return;
    }

    if (trusted_mask == 0u) {
        bool all_sat =
            ((cur_flags & 1u) != 0u || cur_dn.x >= sat_dn) &&
            ((cur_flags & 2u) != 0u || cur_dn.y >= sat_dn) &&
            ((cur_flags & 4u) != 0u || cur_dn.z >= sat_dn) &&
            ((cur_flags & 8u) != 0u || cur_dn.w >= sat_dn);
        imageStore(memory_out, raw_cell, cur_dn * inv_ratio);
        imageStore(count_out, raw_cell, uvec4(temporal_encode_count_byte(1.0, all_sat), 0u, 0u, 0u));
        return;
    }

    vec4 ch_mask = vec4(
        float((trusted_mask & 1u) != 0u),
        float((trusted_mask & 2u) != 0u),
        float((trusted_mask & 4u) != 0u),
        float((trusted_mask & 8u) != 0u));
    float inv_ch_count = 1.0 / max(ch_mask.x + ch_mask.y + ch_mask.z + ch_mask.w, 1.0);
    float d2_cell = dot(z * z, ch_mask) * inv_ch_count;

#ifdef TEMPORAL_ANCHOR_NO_PATCH3X3
    bool any_unexplained = unexplained;
    float d2 = d2_cell;
#else
    uint lx = local_id.x;
    uint ly = local_id.y;
    vec4 sum_z = vec4(0.0);
    vec4 nb_cnt = vec4(0.0);
    bool any_unexplained = unexplained;

    // Развёрнутая 3×3-сумма по shared-памяти по доверенным каналам соседей.
    uint st;
    #define ACCUM_NB(Y, X) \
        st = s_state[Y][X]; \
        if ((st & 15u) != 0u) { \
            sum_z += s_z[Y][X]; \
            nb_cnt += vec4(float((st & 1u) != 0u), float((st & 2u) != 0u), float((st & 4u) != 0u), float((st & 8u) != 0u)); \
            any_unexplained = any_unexplained || ((st & 16u) != 0u); \
        }
    ACCUM_NB(ly - 1u, lx - 1u);
    ACCUM_NB(ly - 1u, lx     );
    ACCUM_NB(ly - 1u, lx + 1u);
    ACCUM_NB(ly     , lx - 1u);
    ACCUM_NB(ly     , lx     );
    ACCUM_NB(ly     , lx + 1u);
    ACCUM_NB(ly + 1u, lx - 1u);
    ACCUM_NB(ly + 1u, lx     );
    ACCUM_NB(ly + 1u, lx + 1u);
    #undef ACCUM_NB

    vec4 patch_terms = (sum_z * sum_z) / max(nb_cnt, vec4(1.0));
    float d2_patch = dot(patch_terms, ch_mask) * inv_ch_count;
    float d2 = max(d2_cell, d2_patch);
#endif

    float rho = 0.0;
    if (!any_unexplained) {
        float mean_linear = dot(hist_dn, ch_mask) * (inv_ch_count * TEMPORAL_INV_DN_SCALE);
        float brightness = clamp(mean_linear / anchor_frame.shadow_params.y, 0.0, 1.0);
        float eff_strictness = anchor_frame.params.w * mix(anchor_frame.shadow_params.x, 1.0, brightness);
        rho = temporal_reliability(d2, eff_strictness);
    }

    float limit = anchor_frame.params.x;
    float strength = anchor_frame.params.z;
    float n_next = min(old_count + 1.0, limit);
    float weight = rho * strength * (n_next - 1.0) / n_next;
    float new_count = min(1.0 / (1.0 - weight), limit);
    vec4 folded_dn = mix(cur_dn, hist_dn, ch_mask * weight);
    bool all_sat =
        ((cur_flags & 1u) != 0u || folded_dn.x >= sat_dn) &&
        ((cur_flags & 2u) != 0u || folded_dn.y >= sat_dn) &&
        ((cur_flags & 4u) != 0u || folded_dn.z >= sat_dn) &&
        ((cur_flags & 8u) != 0u || folded_dn.w >= sat_dn);

    imageStore(memory_out, raw_cell, folded_dn * inv_ratio);
    imageStore(count_out, raw_cell, uvec4(temporal_encode_count_byte(new_count, all_sat), 0u, 0u, 0u));
}
