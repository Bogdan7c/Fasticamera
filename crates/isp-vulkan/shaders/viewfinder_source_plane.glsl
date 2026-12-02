// Вход ISP видоискателя: нормированная плоскость мозаики f32 (сессия 05 плана denoise, «разрез уровней»).
//
// Плоскость пишет отдельный проход (`isp_vulkan::quality::NormalizedPlaneFrontPass`, шейдер `quality_levels_main.glsl`):
//   min(max(raw − чёрный, 0) / (белый − чёрный) · виньетирование(отсчёт) · баланс, белый точки отсчёта)
// Раскладка: строка за строкой, ширина строки = ширина полезной области (без выравнивания), отсчёт (0, 0) —
// левый верхний пиксель полезной области. Ширину строки Rust кладёт в `lens_shading_origin.z` (у камерного
// источника там 0), начало полезной области — в `lens_shading_origin.xy`.
// Включается ПОСЛЕ `viewfinder_isp.glsl` (там объявлены параметры и прототип `read_normalized_cell`).
// Rust до записи проверяет: плоскость ровно ширина × высота полезной области отсчётов f32, кадрирование внутри неё —
// поэтому индексы ниже всегда внутри буфера.
layout(set = 0, binding = 0, std430) readonly buffer NormalizedMosaicPlane {
    float samples[];
} normalized_plane;

vec4 read_normalized_cell(uvec2 origin) {
    // Координаты ячейки в плоскости: от начала полезной области (оно и кадрирование чётные — ячейка не рвётся).
    uvec2 plane_origin = origin - parameters.lens_shading_origin.xy;
    uint row_samples = parameters.lens_shading_origin.z;
    uint upper_left = plane_origin.y * row_samples + plane_origin.x;
    uint lower_left = upper_left + row_samples;
    // Порядок позиций — как у `read_raw_cell`: (x, y), (x+1, y), (x, y+1), (x+1, y+1).
    // Отрицательные значения ниже чёрного живут в плоскости для честного среднего шумодава (DN87) и
    // обрезаются в 0 прямо перед демозаиком (без шумодава картинка равна слитому проходу бит в бит).
    return max(vec4(normalized_plane.samples[upper_left], normalized_plane.samples[upper_left + 1u],
                    normalized_plane.samples[lower_left], normalized_plane.samples[lower_left + 1u]),
               vec4(0.0));
}
