// Передний проход «разреза уровней» по ячейкам 2×2 (план denoise, сессия 05c, бэклог 23):
// одна нить обрабатывает всю ячейку 2×2 — ОДНО обращение к карте виньетирования в центре ячейки
// (`lens_shading_axis_cell_centre_*`, решение 174, как у слитого видоискателя) и один расчёт
// белого точки вместо четырёх.
//
// Продуктовые шейдеры V4 и снимка (`quality_levels_*.comp`, `viewfinder_*.comp`) этим файлом
// не затрагиваются. Формулы бит-в-бит совпадают с `isp_model` при `LensShadingSampling::CellCentre`.
//
// Включающий файл до `#include` определяет `uvec2 raw_pair_at(uint frame_x0, uint frame_y)` —
// два соседних отсчёта `(frame_x0, frame_y)` и `(frame_x0 + 1, frame_y)`.

#include "quality_common.glsl"
#include "lens_shading.glsl"

layout(set = 0, binding = 2, std430) writeonly buffer MosaicPlane {
    float values[];
} mosaic;

float front_finish_sample(
    uint raw,
    uint cell_idx,
    uint x,
    uint y,
    bool shaded,
    vec4 map_gains,
    float clip_level
) {
    float black = frame.black_levels[cell_idx];
    precise float range = frame.white_and_gains.x - black;
#ifdef FRONT_LEVELS_SIGNED_BELOW_BLACK
    precise float linear = divide_correctly_rounded(float(raw) - black, range);
#else
    precise float linear = divide_correctly_rounded(max(float(raw) - black, 0.0), range);
#endif
    uint color = channel_at(x, y);
    precise float shaded_val = linear;
    if (shaded) {
        precise float shading_gain = map_gains[lens_shading_map_channel(color, y)];
        shaded_val = linear * shading_gain;
    }
    float gain = frame.white_and_gains[1u + color];
    precise float balanced = min(shaded_val * gain, clip_level);
    return balanced;
}

void main() {
    uint x0 = gl_GlobalInvocationID.x * 2u;
    uint y0 = gl_GlobalInvocationID.y * 2u;
    if (x0 >= geometry.width || y0 >= geometry.height) {
        return;
    }

    bool shaded = lens_shading_enabled();
    vec4 map_gains = vec4(1.0);
    if (shaded) {
        map_gains = lens_shading_gains(
            lens_shading_axis_cell_centre_x(x0),
            lens_shading_axis_cell_centre_y(y0));
    }
    float clip_level = (frame.white_policy.x != 0u)
        ? lens_shading_white_level(map_gains, frame.white_and_gains.yzw)
        : 1.0;

    uint fx0 = frame.source_area.x + x0;
    uint fy0 = frame.source_area.y + y0;
    uvec2 top_raw = raw_pair_at(fx0, fy0);
    uvec2 bot_raw = raw_pair_at(fx0, fy0 + 1u);

    uint row0 = y0 * geometry.width + x0;
    uint row1 = (y0 + 1u) * geometry.width + x0;
    mosaic.values[row0] = front_finish_sample(top_raw.x, 0u, x0, y0, shaded, map_gains, clip_level);
    mosaic.values[row0 + 1u] = front_finish_sample(top_raw.y, 1u, x0 + 1u, y0, shaded, map_gains, clip_level);
    mosaic.values[row1] = front_finish_sample(bot_raw.x, 2u, x0, y0 + 1u, shaded, map_gains, clip_level);
    mosaic.values[row1 + 1u] = front_finish_sample(bot_raw.y, 3u, x0 + 1u, y0 + 1u, shaded, map_gains, clip_level);
}
