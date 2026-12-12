// Проход 1a слитого шумодава напрямую от RAW10/RAW16 (группа 32×4, 0 Б SLM для HotPixels):
//   * вычисляет уровни (`divide_correctly_rounded`, SignedBelowBlack) + виньетирование + ББ;
//   * при `#ifdef FUSED_RAW_AREA_BOX` делает сепарабельное area-box усреднение по фазам CFA;
//   * иначе читает ячейки 1:1 начиная со смещения `preview_cells_and_virtual.zw`;
//   * при `#ifdef FUSED_RAW_AWB` считает точную статистику AWB/AE ДО HotPixels;
//   * при `is_restart != 0` пишет `memory_out` + `count_out`, иначе `current_dn_out`, а также `current_flags_out`.
// Поиск редких горячих/холодных/битых пикселей вынесен в отдельный проход `fused_hot_detect.comp`.
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;
#ifdef FUSED_RAW_AWB
layout(constant_id = 2) const bool AWB_GROUPS_IN_ONE_TILE = false;
#endif

// Зеркало `isp_vulkan::viewfinder::front_pass::uniforms::ViewfinderFrontParams` (176 байт, 11 строк).
layout(set = 0, binding = 1, std140) uniform ViewfinderFrontParams {
    uvec4 source_area;
    uvec4 valid_extent_and_policy;
    vec4 black_levels;
    vec4 white_and_gains;
    vec4 level_ranges;
    uvec4 crop_cells;
    uvec4 awb_grid;
    vec4 awb_thresholds;
    uvec4 channel_of_position;
    uvec4 preview_cells_and_virtual;
    vec4 preview_scale;
} front;

layout(set = 0, binding = 2, rgba16f) uniform writeonly image2D current_dn_out;
layout(set = 0, binding = 3, r8ui) uniform writeonly uimage2D current_flags_out;
layout(set = 0, binding = 4, rgba16f) uniform writeonly image2D memory_out;
layout(set = 0, binding = 5, r8ui) uniform writeonly uimage2D count_out;

#define FUSED_FRAME_BINDING 6
#define LENS_SHADING_MAP_BINDING 7
#include "lens_shading.glsl"
#include "correctly_rounded_divide.glsl"
#include "fused_common.glsl"

uvec4 front_read_raw_cell(uvec2 frame_origin);

// Максимум сырых отсчётов бокса area-box нужен AWB и сводке уровней (она ищет пересвет сенсора по всему боксу).
#if defined(FUSED_RAW_AWB) || defined(SHADER_SUMMARY_BINDING)
#define FUSED_RAW_TRACK_MAX_RAW
#endif

#ifdef SHADER_SUMMARY_BINDING
// Сводка «уровней» (flight-recorder 01a, стадия `front_levels`): те же пять полей, что у переднего прохода
// видоискателя (`isp-vulkan`, шумодав выключен), считаются здесь на уровневой части прохода — ДО горячих пикселей.
#include "front_levels_summary.glsl"
#endif

#ifdef FUSED_RAW_AWB
layout(set = 0, binding = 8, std430) buffer AwbTiles {
    uint words[];
} awb_tiles;

const uint AWB_SUM_R = 0u;
const uint AWB_SUM_G = 1u;
const uint AWB_SUM_B = 2u;
const uint AWB_USED_CELLS = 3u;
const uint AWB_SATURATED_CELLS = 4u;
const uint AWB_WORDS_PER_TILE = 5u;
const float AWB_QUANT_SCALE = 4095.0;
const uint AWB_LOCAL_TILE_SPAN = 4u;
const uint AWB_LOCAL_WORDS = AWB_LOCAL_TILE_SPAN * AWB_LOCAL_TILE_SPAN * AWB_WORDS_PER_TILE;
const uint NO_TILE = 0xFFFFFFFFu;

shared uint awb_window_sums[AWB_LOCAL_WORDS];
shared uint awb_window_origin_x;
shared uint awb_window_origin_y;
shared uint awb_group_sums[AWB_WORDS_PER_TILE];

uint quantize_awb_sample(float corrected) {
    precise float scaled = clamp(corrected, 0.0, front.awb_thresholds.y) * AWB_QUANT_SCALE;
    precise float rounded = floor(scaled + 0.5);
    return uint(rounded);
}

bool is_saturated_sample(float normalized) {
    return !(normalized < front.awb_thresholds.x);
}

uvec2 front_tile_of_cell(uvec2 crop_cell) {
#ifdef FUSED_RAW_AREA_BOX
    return uvec2(
        crop_cell.x * front.awb_grid.x / front.preview_cells_and_virtual.x,
        crop_cell.y * front.awb_grid.y / front.preview_cells_and_virtual.y);
#else
    return uvec2(
        crop_cell.x * front.awb_grid.x / front.crop_cells.z,
        crop_cell.y * front.awb_grid.y / front.crop_cells.w);
#endif
}

uint awb_global_word(uvec2 tile, uint field) {
    return (tile.y * front.awb_grid.x + tile.x) * AWB_WORDS_PER_TILE + field;
}

void awb_cell_contribution(bool in_crop, vec4 normalized, vec4 corrected, out uvec4 sums_and_used, out uint saturated) {
    sums_and_used = uvec4(0u);
    saturated = 0u;
    if (!in_crop) {
        return;
    }
    bool any_saturated = false;
    for (uint position = 0u; position < 4u; ++position) {
        any_saturated = any_saturated || is_saturated_sample(normalized[position]);
    }
    if (any_saturated) {
        saturated = 1u;
        return;
    }
    for (uint position = 0u; position < 4u; ++position) {
        sums_and_used[front.channel_of_position[position]] += quantize_awb_sample(corrected[position]);
    }
    sums_and_used[AWB_USED_CELLS] = 1u;
}

void add_to_awb_tile(uvec2 tile, uint field, uint value) {
    if (value == 0u) {
        return;
    }
    uvec2 local_tile = tile - uvec2(awb_window_origin_x, awb_window_origin_y);
    if (local_tile.x < AWB_LOCAL_TILE_SPAN && local_tile.y < AWB_LOCAL_TILE_SPAN) {
        uint local_word = (local_tile.y * AWB_LOCAL_TILE_SPAN + local_tile.x) * AWB_WORDS_PER_TILE + field;
        atomicAdd(awb_window_sums[local_word], value);
    } else {
        atomicAdd(awb_tiles.words[awb_global_word(tile, field)], value);
    }
}

void accumulate_awb_window(bool in_crop, uvec2 crop_cell, vec4 normalized, vec4 corrected) {
    uint thread_index = gl_LocalInvocationIndex;
    uint thread_count = gl_WorkGroupSize.x * gl_WorkGroupSize.y;
    for (uint word = thread_index; word < AWB_LOCAL_WORDS; word += thread_count) {
        awb_window_sums[word] = 0u;
    }
    if (thread_index == 0u) {
        awb_window_origin_x = NO_TILE;
        awb_window_origin_y = NO_TILE;
    }
    barrier();

    uvec2 tile = uvec2(0u);
    if (in_crop) {
        tile = front_tile_of_cell(crop_cell);
        atomicMin(awb_window_origin_x, tile.x);
        atomicMin(awb_window_origin_y, tile.y);
    }
    barrier();

    if (in_crop) {
        uvec4 sums_and_used;
        uint saturated;
        awb_cell_contribution(true, normalized, corrected, sums_and_used, saturated);
        for (uint field = AWB_SUM_R; field <= AWB_USED_CELLS; ++field) {
            add_to_awb_tile(tile, field, sums_and_used[field]);
        }
        add_to_awb_tile(tile, AWB_SATURATED_CELLS, saturated);
    }
    barrier();

    for (uint word = thread_index; word < AWB_LOCAL_WORDS; word += thread_count) {
        uint value = awb_window_sums[word];
        if (value != 0u) {
            uint slot = word / AWB_WORDS_PER_TILE;
            uint field = word % AWB_WORDS_PER_TILE;
            uvec2 window_tile = uvec2(awb_window_origin_x + slot % AWB_LOCAL_TILE_SPAN,
                                      awb_window_origin_y + slot / AWB_LOCAL_TILE_SPAN);
            atomicAdd(awb_tiles.words[awb_global_word(window_tile, field)], value);
        }
    }
}

void accumulate_awb_group_in_one_tile(bool in_crop, uvec2 tile, vec4 normalized, vec4 corrected) {
    uvec4 sums_and_used;
    uint saturated;
    awb_cell_contribution(in_crop, normalized, corrected, sums_and_used, saturated);

    uint thread_index = gl_LocalInvocationIndex;
    if (thread_index < AWB_WORDS_PER_TILE) {
        awb_group_sums[thread_index] = 0u;
    }
    barrier();

    if (in_crop) {
        if (sums_and_used.x != 0u) atomicAdd(awb_group_sums[AWB_SUM_R], sums_and_used.x);
        if (sums_and_used.y != 0u) atomicAdd(awb_group_sums[AWB_SUM_G], sums_and_used.y);
        if (sums_and_used.z != 0u) atomicAdd(awb_group_sums[AWB_SUM_B], sums_and_used.z);
        if (sums_and_used.w != 0u) atomicAdd(awb_group_sums[AWB_USED_CELLS], sums_and_used.w);
        if (saturated != 0u) atomicAdd(awb_group_sums[AWB_SATURATED_CELLS], saturated);
    }
    barrier();

    if (thread_index < AWB_WORDS_PER_TILE) {
        uint total = awb_group_sums[thread_index];
        if (total != 0u) {
            atomicAdd(awb_tiles.words[awb_global_word(tile, thread_index)], total);
        }
    }
}
#endif

vec4 fhp_eval_shading_and_clip(
    uvec2 virt_cell,
    vec4 signed_linear,
    bool any_raw_sat,
    out vec4 out_gains,
    out float out_clip,
    out vec4 out_awb_norm,
    out vec4 out_awb_corr
) {
    uint x0 = virt_cell.x * 2u;
    uint y0 = virt_cell.y * 2u;
    bool shaded = lens_shading_enabled();
    vec4 map_gains = vec4(1.0);
    if (shaded) {
        map_gains = lens_shading_gains(
            lens_shading_axis_cell_centre_x(x0),
            lens_shading_axis_cell_centre_y(y0));
    }
    float clip_level = (front.valid_extent_and_policy.z != 0u)
        ? lens_shading_white_level(map_gains, front.white_and_gains.yzw)
        : 1.0;

    uint c0 = front.channel_of_position.x;
    uint c1 = front.channel_of_position.y;
    uint c2 = front.channel_of_position.z;
    uint c3 = front.channel_of_position.w;

    precise float s0 = shaded ? map_gains[lens_shading_map_channel(c0, y0)] : 1.0;
    precise float s1 = shaded ? map_gains[lens_shading_map_channel(c1, y0)] : 1.0;
    precise float s2 = shaded ? map_gains[lens_shading_map_channel(c2, y0 + 1u)] : 1.0;
    precise float s3 = shaded ? map_gains[lens_shading_map_channel(c3, y0 + 1u)] : 1.0;

    float wb0 = front.white_and_gains[1u + c0];
    float wb1 = front.white_and_gains[1u + c1];
    float wb2 = front.white_and_gains[1u + c2];
    float wb3 = front.white_and_gains[1u + c3];

    precise float sh0 = shaded ? (signed_linear.x * s0) : signed_linear.x;
    precise float sh1 = shaded ? (signed_linear.y * s1) : signed_linear.y;
    precise float sh2 = shaded ? (signed_linear.z * s2) : signed_linear.z;
    precise float sh3 = shaded ? (signed_linear.w * s3) : signed_linear.w;

    out_gains = vec4(s0 * wb0, s1 * wb1, s2 * wb2, s3 * wb3);
    out_clip = clip_level;

    precise float b0 = min(sh0 * wb0, clip_level);
    precise float b1 = min(sh1 * wb1, clip_level);
    precise float b2 = min(sh2 * wb2, clip_level);
    precise float b3 = min(sh3 * wb3, clip_level);
#ifdef SHADER_SUMMARY_BINDING
    // Сводка только наблюдает: `unclipped_*` — те же произведения, что под `min` выше (потолок строго `>`).
    precise float unclipped0 = sh0 * wb0;
    precise float unclipped1 = sh1 * wb1;
    precise float unclipped2 = sh2 * wb2;
    precise float unclipped3 = sh3 * wb3;
    front_levels_summary_note_position(signed_linear.x, unclipped0, clip_level, s0);
    front_levels_summary_note_position(signed_linear.y, unclipped1, clip_level, s1);
    front_levels_summary_note_position(signed_linear.z, unclipped2, clip_level, s2);
    front_levels_summary_note_position(signed_linear.w, unclipped3, clip_level, s3);
#endif

    precise float n0 = any_raw_sat ? front.awb_thresholds.x : max(signed_linear.x, 0.0);
    precise float n1 = any_raw_sat ? front.awb_thresholds.x : max(signed_linear.y, 0.0);
    precise float n2 = any_raw_sat ? front.awb_thresholds.x : max(signed_linear.z, 0.0);
    precise float n3 = any_raw_sat ? front.awb_thresholds.x : max(signed_linear.w, 0.0);
    out_awb_norm = vec4(n0, n1, n2, n3);
    out_awb_corr = shaded ? vec4(n0 * s0, n1 * s1, n2 * s2, n3 * s3) : out_awb_norm;

    return vec4(b0, b1, b2, b3);
}

#ifdef FUSED_RAW_AREA_BOX
vec4 fhp_eval_area_box_cell(
    uvec2 cell,
    out vec4 out_gains,
    out float out_clip,
    out vec4 out_awb_norm,
    out vec4 out_awb_corr
) {
    uint src_crop_x0 = front.crop_cells.x;
    uint src_crop_y0 = front.crop_cells.y;
    uint src_crop_cw = front.crop_cells.z;
    uint src_crop_ch = front.crop_cells.w;
    float scale_x = front.preview_scale.x;
    float scale_y = front.preview_scale.y;

    float x0f = float(cell.x) * scale_x;
    float x1f = float(cell.x + 1u) * scale_x;
    uint ix_start = min(uint(floor(x0f)), src_crop_cw - 1u);
    uint ix_end = min(max(uint(ceil(x1f)), ix_start + 1u), src_crop_cw);

    float y0f = float(cell.y) * scale_y;
    float y1f = float(cell.y + 1u) * scale_y;
    uint iy_start = min(uint(floor(y0f)), src_crop_ch - 1u);
    uint iy_end = min(max(uint(ceil(y1f)), iy_start + 1u), src_crop_ch);

    // Линейную нормировку и переполнение порога AWB выносим за цикл по боксу:
    // сумма весов линейна по отсчётам, а условие пересвета монотонно по `max_raw`.
    vec4 sum_raw = vec4(0.0);
    float sum_w = 0.0;
#ifdef FUSED_RAW_TRACK_MAX_RAW
    uvec4 max_raw = uvec4(0u);
#endif

    for (uint iy = iy_start; iy < iy_end; ++iy) {
        float wy = min(float(iy + 1u), y1f) - max(float(iy), y0f);
        if (wy <= 0.0) {
            continue;
        }
        vec4 row_raw = vec4(0.0);
        float row_w = 0.0;
        uint src_y = front.source_area.y + (src_crop_y0 + iy) * 2u;
        for (uint ix = ix_start; ix < ix_end; ++ix) {
            float wx = min(float(ix + 1u), x1f) - max(float(ix), x0f);
            if (wx <= 0.0) {
                continue;
            }
            uint src_x = front.source_area.x + (src_crop_x0 + ix) * 2u;
            uvec4 raw_cell = front_read_raw_cell(uvec2(src_x, src_y));
            row_raw += wx * vec4(raw_cell);
            row_w += wx;
#ifdef FUSED_RAW_TRACK_MAX_RAW
            max_raw = max(max_raw, raw_cell);
#endif
        }
        sum_raw += wy * row_raw;
        sum_w += wy * row_w;
    }
    vec4 mean_linear = vec4(0.0);
    if (sum_w > 0.0) {
        vec4 mean_raw = sum_raw / sum_w;
        for (uint p = 0u; p < 4u; ++p) {
            mean_linear[p] = divide_correctly_rounded(
                mean_raw[p] - front.black_levels[p],
                front.level_ranges[p]);
        }
    }
#ifdef SHADER_SUMMARY_BINDING
    front_levels_summary_note_sensor(max_raw);
#endif
    bool any_raw_sat = false;
#ifdef FUSED_RAW_AWB
    vec4 sat_raw_guard = front.black_levels + (front.awb_thresholds.x - 1e-4) * front.level_ranges;
    if (sum_w > 0.0 && (front.awb_thresholds.x <= 1e-4 || any(greaterThanEqual(vec4(max_raw), sat_raw_guard)))) {
        for (uint p = 0u; p < 4u; ++p) {
            precise float max_sl = divide_correctly_rounded(
                float(max_raw[p]) - front.black_levels[p],
                front.level_ranges[p]);
            if (!(max(max_sl, 0.0) < front.awb_thresholds.x)) {
                any_raw_sat = true;
            }
        }
    }
#endif
    uvec2 virt_cell = cell + front.preview_cells_and_virtual.zw;
    return fhp_eval_shading_and_clip(
        virt_cell,
        mean_linear,
        any_raw_sat,
        out_gains,
        out_clip,
        out_awb_norm,
        out_awb_corr);
}
#else
vec4 fhp_eval_raw_cell(
    uvec2 src_cell,
    out vec4 out_gains,
    out float out_clip,
    out vec4 out_awb_norm,
    out vec4 out_awb_corr
) {
    uvec2 frame_origin = front.source_area.xy + src_cell * 2u;
    uvec4 raw_cell = front_read_raw_cell(frame_origin);
#ifdef SHADER_SUMMARY_BINDING
    front_levels_summary_note_sensor(raw_cell);
#endif

    precise float sl0 = divide_correctly_rounded(float(raw_cell.x) - front.black_levels.x, front.level_ranges.x);
    precise float sl1 = divide_correctly_rounded(float(raw_cell.y) - front.black_levels.y, front.level_ranges.y);
    precise float sl2 = divide_correctly_rounded(float(raw_cell.z) - front.black_levels.z, front.level_ranges.z);
    precise float sl3 = divide_correctly_rounded(float(raw_cell.w) - front.black_levels.w, front.level_ranges.w);

    return fhp_eval_shading_and_clip(
        src_cell,
        vec4(sl0, sl1, sl2, sl3),
        false,
        out_gains,
        out_clip,
        out_awb_norm,
        out_awb_corr);
}
#endif

void main() {
    uint width = fused_frame.extent_and_flags.x;
    uint height = fused_frame.extent_and_flags.y;
    uint cw = width >> 1u;
    uint ch = height >> 1u;

    uvec2 cell = gl_GlobalInvocationID.xy;
    bool inside = cell.x < cw && cell.y < ch;

    vec4 awb_norm = vec4(0.0);
    vec4 awb_corr = vec4(0.0);

#ifdef SHADER_SUMMARY_BINDING
    // Сводка: begin()/end() звать ВСЕМИ нитями группы (внутри барьеры), раннего return здесь нет.
    shader_summary_group_begin();
#endif

    if (inside) {
        vec4 cell_gains;
        float cell_clip;
#ifdef FUSED_RAW_AREA_BOX
        vec4 v = fhp_eval_area_box_cell(cell, cell_gains, cell_clip, awb_norm, awb_corr);
#else
        uvec2 src_cell = cell + front.preview_cells_and_virtual.zw;
        vec4 v = fhp_eval_raw_cell(src_cell, cell_gains, cell_clip, awb_norm, awb_corr);
#endif
#ifdef SHADER_SUMMARY_BINDING
        front_levels_summary_flush(v);
#endif
        vec4 linear = v / cell_gains;
        float sat = fused_frame.shadow_and_sat.z;

        uint clipped_bits = 0u;
        if (v.x >= cell_clip) clipped_bits |= 16u;
        if (v.y >= cell_clip) clipped_bits |= 32u;
        if (v.z >= cell_clip) clipped_bits |= 64u;
        if (v.w >= cell_clip) clipped_bits |= 128u;

        uint untrusted_bits = 0u;
        if ((clipped_bits & 16u) != 0u || linear.x >= sat) untrusted_bits |= 1u;
        if ((clipped_bits & 32u) != 0u || linear.y >= sat) untrusted_bits |= 2u;
        if ((clipped_bits & 64u) != 0u || linear.z >= sat) untrusted_bits |= 4u;
        if ((clipped_bits & 128u) != 0u || linear.w >= sat) untrusted_bits |= 8u;

        imageStore(current_flags_out, ivec2(cell), uvec4(untrusted_bits | clipped_bits, 0u, 0u, 0u));
        vec4 dn = linear * FUSED_DN_SCALE;
        if (fused_frame.extent_and_flags.z == 1u) {
            bool all_untrusted = (untrusted_bits == 0xfu);
            imageStore(memory_out, ivec2(cell), dn);
            imageStore(count_out, ivec2(cell), uvec4(fused_encode_count_byte(1.0, all_untrusted), 0u, 0u, 0u));
        } else {
            imageStore(current_dn_out, ivec2(cell), dn);
        }
    }

#ifdef FUSED_RAW_AWB
#ifdef FUSED_RAW_AREA_BOX
    uint wg_x0 = gl_WorkGroupID.x * gl_WorkGroupSize.x;
    uint wg_y0 = gl_WorkGroupID.y * gl_WorkGroupSize.y;
    if (wg_x0 < cw && wg_y0 < ch) {
        if (AWB_GROUPS_IN_ONE_TILE) {
            uvec2 tile = front_tile_of_cell(uvec2(wg_x0, wg_y0));
            accumulate_awb_group_in_one_tile(inside, tile, awb_norm, awb_corr);
        } else {
            uvec2 crop_cell = inside ? cell : uvec2(0u);
            accumulate_awb_window(inside, crop_cell, awb_norm, awb_corr);
        }
    }
#else
    uint wg_x0 = front.preview_cells_and_virtual.z + gl_WorkGroupID.x * gl_WorkGroupSize.x;
    uint wg_y0 = front.preview_cells_and_virtual.w + gl_WorkGroupID.y * gl_WorkGroupSize.y;
    uint wg_x1 = min(wg_x0 + gl_WorkGroupSize.x, front.preview_cells_and_virtual.z + cw);
    uint wg_y1 = min(wg_y0 + gl_WorkGroupSize.y, front.preview_cells_and_virtual.w + ch);
    uint crop_x0 = front.crop_cells.x;
    uint crop_y0 = front.crop_cells.y;
    uint crop_x1 = crop_x0 + front.crop_cells.z;
    uint crop_y1 = crop_y0 + front.crop_cells.w;
    uvec2 src_cell = cell + front.preview_cells_and_virtual.zw;
    if (wg_x1 > crop_x0 && wg_x0 < crop_x1 && wg_y1 > crop_y0 && wg_y0 < crop_y1) {
        bool in_crop = inside && src_cell.x >= crop_x0 && src_cell.x < crop_x1 && src_cell.y >= crop_y0 && src_cell.y < crop_y1;
        if (AWB_GROUPS_IN_ONE_TILE) {
            uvec2 inter_cell = uvec2(max(wg_x0, crop_x0) - crop_x0, max(wg_y0, crop_y0) - crop_y0);
            uvec2 tile = front_tile_of_cell(inter_cell);
            accumulate_awb_group_in_one_tile(in_crop, tile, awb_norm, awb_corr);
        } else {
            uvec2 crop_cell = in_crop ? uvec2(src_cell.x - crop_x0, src_cell.y - crop_y0) : uvec2(0u);
            accumulate_awb_window(in_crop, crop_cell, awb_norm, awb_corr);
        }
    }
#endif
#endif
#ifdef SHADER_SUMMARY_BINDING
    shader_summary_group_end();
#endif
}