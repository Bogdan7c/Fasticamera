// Продуктовый передний проход видоискателя (план denoise, сессия 08):
// одна нить обрабатывает ячейку 2×2 полезной области кадра (1 выборка карты виньетирования в центре ячейки,
// решение 174), пишет нормированную мозаику со знаковыми значениями ниже чёрного (`SignedBelowBlack`, DN87)
// в плоскость `f32` и при `#ifdef VIEWFINDER_FRONT_AWB` одновременно копит статистику AWB/AE по кадрированию.
//
// Включающий файл ДО `#include` задаёт:
//   * привязку 0 (RAW10 storage buffer или RAW16 sampled image) и тело `uvec4 front_read_raw_cell(uvec2 frame_origin)`
//     с позициями (x,y), (x+1,y), (x,y+1), (x+1,y+1) в координатах буфера кадра;
//   * при `#ifdef VIEWFINDER_FRONT_AWB` — привязку 4 (`buffer AwbTiles`).
//
// Раскладка uniform-блока (binding 1, std140) — зеркало `viewfinder/front_pass/uniforms.rs`.

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;

#ifdef VIEWFINDER_FRONT_AWB
layout(constant_id = 2) const bool AWB_GROUPS_IN_ONE_TILE = false;
#endif

layout(set = 0, binding = 1, std140) uniform ViewfinderFrontParams {
    // x, y — левый верхний угол полезной области в буфере; z — шаг строки RAW10 (байт); w — код CFA (0..3).
    uvec4 source_area;
    // x, y — ширина и высота полезной области (отсчёты, чётные); z — политика белого (0: 1.0, 1: по точке); w — 0.
    uvec4 valid_extent_and_policy;
    // Чёрный уровень по 4 позициям ячейки 2×2 (порядок строк).
    vec4 black_levels;
    // x — белый уровень; y, z, w — усиления баланса белого R, G, B.
    vec4 white_and_gains;
    // `white - black[p]` по позициям 0..3 (те же f32, что в эталоне и слитом видоискателе).
    vec4 level_ranges;
    // Кадрирование в ячейках 2×2 относительно полезной области: x, y — смещение; z, w — ширина и высота.
    uvec4 crop_cells;
    // Сетка статистики AWB: x — столбцы, y — строки, z, w — 0.
    uvec4 awb_grid;
    // Порог пересвета AWB (x), потолок сумм AWB `sum_headroom` (y), z, w — 0.
    vec4 awb_thresholds;
    // Цвет фильтра позиций 0..3 ячейки: 0 — R, 1 — G, 2 — B.
    uvec4 channel_of_position;
    // x, y — размер выхода (ячейки 2×2); z, w — смещение чтения (1:1) или виртуального кадрирования (area-box), ячейки.
    uvec4 preview_cells_and_virtual;
    // Шаг area-box по осям: x = scale_x, y = scale_y, z, w = 0.
    vec4 preview_scale;
} front;

#ifdef VIEWFINDER_FRONT_OUTPUT_CELL_IMAGE
layout(set = 0, binding = 2, rgba16f) uniform writeonly image2D mosaic_cells;
#else
layout(set = 0, binding = 2, std430) writeonly buffer MosaicPlane {
    float values[];
} mosaic;
#endif

#define LENS_SHADING_MAP_BINDING 3
#include "lens_shading.glsl"
#include "correctly_rounded_divide.glsl"

uvec4 front_read_raw_cell(uvec2 frame_origin);

// Максимум сырых отсчётов бокса area-box нужен AWB и сводке уровней (она ищет пересвет сенсора по всему боксу).
#if defined(VIEWFINDER_FRONT_AWB) || defined(SHADER_SUMMARY_BINDING)
#define VIEWFINDER_FRONT_TRACK_MAX_RAW
#endif

#ifdef SHADER_SUMMARY_BINDING
// Сводка «уровней» (flight-recorder 01a, стадия `front_levels`); поля и определения — в заголовке.
#include "front_levels_summary.glsl"
#endif

#ifdef VIEWFINDER_FRONT_AWB
layout(set = 0, binding = 4, std430) buffer AwbTiles {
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
#ifdef VIEWFINDER_FRONT_AREA_BOX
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
    if (gl_LocalInvocationIndex < AWB_WORDS_PER_TILE) {
        awb_group_sums[gl_LocalInvocationIndex] = 0u;
    }
    barrier();
    for (uint field = AWB_SUM_R; field <= AWB_USED_CELLS; ++field) {
        if (sums_and_used[field] != 0u) {
            atomicAdd(awb_group_sums[field], sums_and_used[field]);
        }
    }
    if (saturated != 0u) {
        atomicAdd(awb_group_sums[AWB_SATURATED_CELLS], saturated);
    }
    barrier();
    if (gl_LocalInvocationIndex < AWB_WORDS_PER_TILE) {
        uint total = awb_group_sums[gl_LocalInvocationIndex];
        if (total != 0u) {
            atomicAdd(awb_tiles.words[awb_global_word(tile, gl_LocalInvocationIndex)], total);
        }
    }
}
#endif

void main() {
    uvec2 cell = gl_GlobalInvocationID.xy;
    uint out_cells_w = front.preview_cells_and_virtual.x;
    uint out_cells_h = front.preview_cells_and_virtual.y;
    bool inside = cell.x < out_cells_w && cell.y < out_cells_h;

    vec4 awb_norm = vec4(0.0);
    vec4 awb_corr = vec4(0.0);

#ifdef SHADER_SUMMARY_BINDING
    // Сводка: begin()/end() звать ВСЕМИ нитями группы (внутри барьеры), раннего return здесь нет.
    shader_summary_group_begin();
#endif

#ifdef VIEWFINDER_FRONT_AREA_BOX
    if (inside) {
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
#ifdef VIEWFINDER_FRONT_TRACK_MAX_RAW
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
#ifdef VIEWFINDER_FRONT_TRACK_MAX_RAW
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
#ifdef VIEWFINDER_FRONT_AWB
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

        uint x0_virt = (front.preview_cells_and_virtual.z + cell.x) * 2u;
        uint y0_virt = (front.preview_cells_and_virtual.w + cell.y) * 2u;
        bool shaded = lens_shading_enabled();
        vec4 map_gains = vec4(1.0);
        if (shaded) {
            map_gains = lens_shading_gains(
                lens_shading_axis_cell_centre_x(x0_virt),
                lens_shading_axis_cell_centre_y(y0_virt));
        }
        float clip_level = (front.valid_extent_and_policy.z != 0u)
            ? lens_shading_white_level(map_gains, front.white_and_gains.yzw)
            : 1.0;

        vec4 plane_out;
        for (uint p = 0u; p < 4u; ++p) {
            uint color = front.channel_of_position[p];
            uint row_y = y0_virt + (p >> 1u);
            precise float shading_gain = shaded ? map_gains[lens_shading_map_channel(color, row_y)] : 1.0;
            precise float shaded_signed = shaded ? (mean_linear[p] * shading_gain) : mean_linear[p];
            float wb = front.white_and_gains[1u + color];
            precise float balanced = min(shaded_signed * wb, clip_level);
            plane_out[p] = balanced;
#ifdef SHADER_SUMMARY_BINDING
            precise float unclipped_balanced = shaded_signed * wb;
            front_levels_summary_note_position(mean_linear[p], unclipped_balanced, clip_level, shading_gain);
#endif
#ifdef VIEWFINDER_FRONT_AWB
            precise float norm_clamped = any_raw_sat ? front.awb_thresholds.x : max(mean_linear[p], 0.0);
            awb_norm[p] = norm_clamped;
            awb_corr[p] = shaded ? (norm_clamped * shading_gain) : norm_clamped;
#endif
        }
#ifdef SHADER_SUMMARY_BINDING
        front_levels_summary_flush(plane_out);
#endif
        imageStore(mosaic_cells, ivec2(cell), plane_out * 1024.0);
    }

#ifdef VIEWFINDER_FRONT_AWB
    uint wg_x0 = gl_WorkGroupID.x * gl_WorkGroupSize.x;
    uint wg_y0 = gl_WorkGroupID.y * gl_WorkGroupSize.y;
    if (wg_x0 < out_cells_w && wg_y0 < out_cells_h) {
        if (AWB_GROUPS_IN_ONE_TILE) {
            uvec2 tile = front_tile_of_cell(uvec2(wg_x0, wg_y0));
            accumulate_awb_group_in_one_tile(inside, tile, awb_norm, awb_corr);
        } else {
            uvec2 crop_cell = inside ? cell : uvec2(0u);
            accumulate_awb_window(inside, crop_cell, awb_norm, awb_corr);
        }
    }
#endif
#else
    if (inside) {
        uvec2 src_cell = cell + front.preview_cells_and_virtual.zw;
        uint x0 = src_cell.x * 2u;
        uint y0 = src_cell.y * 2u;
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

        uvec2 frame_origin = front.source_area.xy + uvec2(x0, y0);
        uvec4 raw_cell = front_read_raw_cell(frame_origin);
#ifdef SHADER_SUMMARY_BINDING
        front_levels_summary_note_sensor(raw_cell);
#endif

        vec4 plane_out;
        for (uint p = 0u; p < 4u; ++p) {
            precise float signed_linear = divide_correctly_rounded(
                float(raw_cell[p]) - front.black_levels[p],
                front.level_ranges[p]);
            uint color = front.channel_of_position[p];
            uint row_y = y0 + (p >> 1u);
            precise float shading_gain = shaded ? map_gains[lens_shading_map_channel(color, row_y)] : 1.0;
            precise float shaded_signed = shaded ? (signed_linear * shading_gain) : signed_linear;
            float wb = front.white_and_gains[1u + color];
            precise float balanced = min(shaded_signed * wb, clip_level);
            plane_out[p] = balanced;
#ifdef SHADER_SUMMARY_BINDING
            precise float unclipped_balanced = shaded_signed * wb;
            front_levels_summary_note_position(signed_linear, unclipped_balanced, clip_level, shading_gain);
#endif
#ifdef VIEWFINDER_FRONT_AWB
            precise float norm_clamped = max(signed_linear, 0.0);
            awb_norm[p] = norm_clamped;
            awb_corr[p] = shaded ? (norm_clamped * shading_gain) : norm_clamped;
#endif
        }
#ifdef SHADER_SUMMARY_BINDING
        front_levels_summary_flush(plane_out);
#endif

#ifdef VIEWFINDER_FRONT_OUTPUT_CELL_IMAGE
        imageStore(mosaic_cells, ivec2(cell), plane_out * 1024.0);
#else
        uint valid_width = front.valid_extent_and_policy.x;
        uint row0 = y0 * valid_width + x0;
        uint row1 = (y0 + 1u) * valid_width + x0;
        mosaic.values[row0] = plane_out.x;
        mosaic.values[row0 + 1u] = plane_out.y;
        mosaic.values[row1] = plane_out.z;
        mosaic.values[row1 + 1u] = plane_out.w;
#endif
    }

#ifdef VIEWFINDER_FRONT_AWB
    uint wg_x0 = front.preview_cells_and_virtual.z + gl_WorkGroupID.x * gl_WorkGroupSize.x;
    uint wg_y0 = front.preview_cells_and_virtual.w + gl_WorkGroupID.y * gl_WorkGroupSize.y;
    uint wg_x1 = min(wg_x0 + gl_WorkGroupSize.x, front.preview_cells_and_virtual.z + out_cells_w);
    uint wg_y1 = min(wg_y0 + gl_WorkGroupSize.y, front.preview_cells_and_virtual.w + out_cells_h);
    uint crop_x0 = front.crop_cells.x;
    uint crop_y0 = front.crop_cells.y;
    uint crop_x1 = crop_x0 + front.crop_cells.z;
    uint crop_y1 = crop_y0 + front.crop_cells.w;
    uvec2 src_cell = cell + front.preview_cells_and_virtual.zw;
    // Проверка пересечения группы с кадрированием однородна для всех нитей рабочей группы.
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
