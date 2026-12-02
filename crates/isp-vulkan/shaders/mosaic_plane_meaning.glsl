// Смысл нормированной плоскости мозаики для стадий над ней (план denoise, сессия 05, пакет B1). Зеркало CPU —
// isp_vulkan::plane_meaning (PlaneMeaningFacts); там же — зачем это нужно.
//
// Плоскость хранит v = min(linear · s · wb, clip), linear = max(raw − чёрный, 0) / (белый − чёрный)
// (quality_levels_main.glsl). Здесь — функции, отвечающие на вопросы о ЛЮБОМ отсчёте плоскости:
//   plane_sample_color(xy)           — цвет фильтра (0 красный, 1 зелёный, 2 синий);
//   plane_lens_shading_applied()     — применялось ли виньетирование (иначе s = 1 и умножения не было);
//   plane_shading_gain(xy)           — s: то же число, что проход уровней взял из карты (та же выборка «по отсчёту»
//                                      из lens_shading.glsl, тот же канал карты);
//   plane_white_balance_gain(xy)     — wb цвета отсчёта;
//   plane_sample_gain(xy)            — g = s · wb (одно умножение f32; уровни умножали по очереди (linear·s)·wb,
//                                      поэтому v / g = linear с точностью до пары ULP, не бит в бит);
//   plane_clip_level(xy)             — уровень обрезки: 1,0 у прежней основы, свой белый точки L у основ в рабочем
//                                      пространстве (min_c(s_c · wb_c), lens_shading_white_level);
//   plane_sample_clipped(xy, v)      — v обрезан (v ≥ clip): правда значения ≥ v, но неизвестна;
//   plane_saturation_threshold(xy)   — min(g, clip): отсчёт с raw ≥ белый (linear ≥ 1) даёт v ≥ порога;
//   plane_sample_saturated_or_clipped(xy, v) — v ≥ порога: насыщен на сенсоре или обрезан, доверять нельзя.
//     Ниже порога отсчёт честный (raw < белый и не обрезан). У нынешних писателей g ≥ clip всегда (усиления карты
//     ≥ 1, баланс max(N)/N_c ≥ 1, белый точки L = min_c g_c ≤ g), поэтому порог = clip и признак совпадает с
//     plane_sample_clipped: насыщение сенсора по плоскости от обрезки НЕ отличить. min(g, clip) оставлен, чтобы
//     признак оставался верным, если появится писатель с g < clip.
//
// Координаты xy — координаты ПЛОСКОСТИ: (0, 0) — левый верхний пиксель полезной области (плоскость покрывает её
// целиком), поэтому они же — координаты карты виньетирования. Цвет — по коду раскладки CFA из блока смысла
// (0 RGGB, 1 GRBG, 2 GBRG, 3 BGGR) и позиции в квадрате 2×2 от этого угла (тот же порядок, что `channel_at` в
// quality_common.glsl; quality_common сюда не включается — у стадии свои push-константы и размер группы).
//
// Включающий файл ДО #include задаёт номера привязок (set 0) и ставит в свой набор ресурсы
// isp_vulkan::plane_meaning::PlaneMeaningBindings:
//   #define PLANE_MEANING_BINDING     <n>   — uniform PlaneMeaningParameters (bindings.parameters());
//   #define LENS_SHADING_MAP_BINDING  <m>   — readonly storage карта (bindings.lens_shading_map()).
// И включает расширение GL_GOOGLE_include_directive. Файл защищён от повторного включения.
#ifndef MOSAIC_PLANE_MEANING_GLSL
#define MOSAIC_PLANE_MEANING_GLSL

#include "lens_shading.glsl"

// Раскладка байт (std140, 4 строки по 16 байт) пишет Rust: PlaneMeaningFacts::uniform_bytes.
layout(set = 0, binding = PLANE_MEANING_BINDING, std140) uniform PlaneMeaningParameters {
    // Чёрный уровень по позициям квадрата 2×2 (порядок строк).
    vec4 black_levels;
    // x — белый уровень; y, z, w — усиления баланса R, G, B.
    vec4 white_and_gains;
    // x — код раскладки CFA; y — политика обрезки (0 — один уровень, 1 — свой белый точки);
    // z — выборка карты виньетирования (0 — по отсчёту V4/фото, 1 — в центре ячейки 2×2 переднего прохода);
    // w — нижняя граница (0 — обрезка в 0, 1 — знаковые значения ниже чёрного).
    uvec4 layout_and_policy;
    // x — уровень обрезки при политике 0; y, z, w — 0.
    vec4 uniform_clip;
} plane_meaning;

const uint PLANE_COLOR_RED = 0u;
const uint PLANE_COLOR_GREEN = 1u;
const uint PLANE_COLOR_BLUE = 2u;
const uint PLANE_CLIP_UNIFORM = 0u;
const uint PLANE_CLIP_PER_POINT = 1u;

uint plane_sample_color(uvec2 xy) {
    const uint COLORS[16] = uint[16](
        0u, 1u, 1u, 2u,
        1u, 0u, 2u, 1u,
        1u, 2u, 0u, 1u,
        2u, 1u, 1u, 0u);
    return COLORS[plane_meaning.layout_and_policy.x * 4u + (xy.y & 1u) * 2u + (xy.x & 1u)];
}

bool plane_lens_shading_applied() {
    return lens_shading_enabled();
}

// Усиления четырёх каналов карты в точке отсчёта (vec4(1) без виньетирования — как у прохода уровней).
vec4 plane_map_gains(uvec2 xy) {
    vec4 map_gains = vec4(1.0);
    if (lens_shading_enabled()) {
        if (plane_meaning.layout_and_policy.z != 0u) {
            uvec2 origin = xy & ~1u;
            map_gains = lens_shading_gains(
                lens_shading_axis_cell_centre_x(origin.x),
                lens_shading_axis_cell_centre_y(origin.y));
        } else {
            map_gains = lens_shading_gains(lens_shading_axis_x(xy.x), lens_shading_axis_y(xy.y));
        }
    }
    return map_gains;
}

float plane_shading_gain(uvec2 xy) {
    if (!lens_shading_enabled()) {
        return 1.0;
    }
    return plane_map_gains(xy)[lens_shading_map_channel(plane_sample_color(xy), xy.y)];
}

float plane_white_balance_gain(uvec2 xy) {
    return plane_meaning.white_and_gains[1u + plane_sample_color(xy)];
}

float plane_sample_gain(uvec2 xy) {
    precise float gain = plane_shading_gain(xy) * plane_white_balance_gain(xy);
    return gain;
}

float plane_clip_level(uvec2 xy) {
    if (plane_meaning.layout_and_policy.y == PLANE_CLIP_UNIFORM) {
        return plane_meaning.uniform_clip.x;
    }
    return lens_shading_white_level(plane_map_gains(xy), plane_meaning.white_and_gains.yzw);
}

bool plane_sample_clipped(uvec2 xy, float value) {
    return value >= plane_clip_level(xy);
}

float plane_saturation_threshold(uvec2 xy) {
    return min(plane_sample_gain(xy), plane_clip_level(xy));
}

bool plane_sample_saturated_or_clipped(uvec2 xy, float value) {
    return value >= plane_saturation_threshold(xy);
}

#endif
