// Усиление g = s · wb и уровень обрезки отсчёта для шейдеров временного слоя — ОДНИМ обходом карты виньетирования.
//
// Смысл обоих чисел — у смысла плоскости (mosaic_plane_meaning.glsl: plane_sample_gain и plane_clip_level); здесь
// они собраны из тех же функций (plane_map_gains, plane_sample_color, lens_shading_map_channel,
// plane_white_balance_gain, lens_shading_white_level) с тем же порядком умножения, но усиления карты в точке берутся
// один раз, а не дважды (plane_clip_level при обрезке «своя в каждой точке» обходит карту заново, и компилятор Adreno
// этот повтор не убирает). Цена на Adreno 740 (стенд `temporal_ablation`, пакет H сессии 05), ответ бит в бит
// прежний: кандидат 1 14,3 → 8,6 мс прохода, кандидат 2 22,8 → 19,4 мс, начало памяти 8,8 → 4,6 мс.
// Место такой функции — рядом с plane_sample_gain в mosaic_plane_meaning.glsl (isp-vulkan); пока она здесь, потому
// что её зовут только шейдеры слоя.
//
// Опыт цены стенда TEMPORAL_ABLATION_CONSTANT_GAIN (temporal_ablation_*.comp; в SPIR-V продукта его нет): без карты —
// g = баланс белого, обрезка — белый точки без карты (ответ другой: только чтобы узнать цену карты).
//
// Включающий файл включает до этого mosaic_plane_meaning.glsl.
#ifndef TEMPORAL_GAIN_GLSL
#define TEMPORAL_GAIN_GLSL

// Усиление и уровень обрезки одного отсчёта.
struct TemporalGainAndClip {
    float gain;
    float clip_level;
};

TemporalGainAndClip temporal_gain_and_clip(uvec2 xy) {
    TemporalGainAndClip result;
#ifdef TEMPORAL_ABLATION_CONSTANT_GAIN
    result.gain = plane_white_balance_gain(xy);
    result.clip_level = lens_shading_white_level(vec4(1.0), plane_meaning.white_and_gains.yzw);
#else
    // Усиления четырёх каналов карты в точке (vec4(1) без виньетирования) — один раз на отсчёт.
    vec4 map_gains = plane_map_gains(xy);
    // plane_shading_gain: канал карты по цвету отсчёта; без коррекции s = 1.
    float shading = 1.0;
    if (lens_shading_enabled()) {
        shading = map_gains[lens_shading_map_channel(plane_sample_color(xy), xy.y)];
    }
    // plane_sample_gain: одно умножение f32 без слияния (precise), как у прохода уровней.
    precise float gain = shading * plane_white_balance_gain(xy);
    result.gain = gain;
    // plane_clip_level: один уровень на кадр или белый точки из тех же усилений карты.
    if (plane_meaning.layout_and_policy.y == PLANE_CLIP_UNIFORM) {
        result.clip_level = plane_meaning.uniform_clip.x;
    } else {
        result.clip_level = lens_shading_white_level(map_gains, plane_meaning.white_and_gains.yzw);
    }
#endif
    return result;
}

#endif
