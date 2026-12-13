// Сводка слитого видео-хвоста `video_fused_{ha,warp}_{dual_lut,acescct}_*` (flight-recorder 01a, стадия `video_tail`;
// сессия 03 добавила четыре поля варпа — стадия `video_warp` слоя `stabilization`).
// Подключается ТОЛЬКО из тел хвоста внутри `#ifdef SHADER_SUMMARY_BINDING`; механизм (зоны, shared-сложение,
// барьеры, заголовок) — `shader_summary.glsl` из `gpu-vulkan`. Здесь — смысл одиннадцати полей и их подсчёт.
//
// ОДИН проход — две записи журнала: поля 0..=6 — запись `video_tail` (слой `processing_zoom`), поля 6..=10 — запись
// `video_warp` (слой `stabilization`); `edge_px` (поле 6) входит в обе. Поля 7..=10 считает только варп (подсчёт — в
// `video_fused_warp_summary.glsl`); у вариантов без варпа (`ha`) они остаются нулями (а «минимум» — пределом), и запись
// `video_warp` для них не пишется. Порядок и имена зеркалит `video/tail_summary_fields.rs`.
//
// Единица стадии — ПИКСЕЛЬ выхода цепочки (нить обрабатывает ячейку 2×2 = 4 пикселя). Все пиксельные поля
// считаются по значению `stored` — тому, что хвост пишет в картинку (до округления формата), поэтому половинное
// превью и окно кодера сводку не меняют. Пороги — на шкале 10-битной картинки хвоста (код 0..1023).
//
// Поля (порядок = номер поля; имена зеркалят `VIDEO_TAIL_SUMMARY_FIELDS` в `video/tail_summary.rs`):
//   0 clipped_px              — пикселей, у которых ЛЮБОЙ канал выхода >= 1 - 0.5/1023 (код 1023);
//   1 crushed_px              — пикселей, у которых ВСЕ каналы выхода <= 0.5/1023 (код 0);
//   2 over_range_px           — пикселей, чей вход в таблицу выше её верха (необрезанная координата шейпера > 1 хотя
//                               бы по одному каналу): сцена ярче диапазона таблицы. В ACEScct-телах — линейный AP1
//                               канал, чей ACEScct-код выше 1 (линейно выше ~222.9 от белого);
//   3 out_of_gamut_px         — пикселей с отрицательной компонентой на входе в таблицу ДО обрезки в нуль: вне
//                               рабочего охвата (у основы `Legacy` — вне охвата основных цветов экрана до сжатия
//                               охвата). Вход `entering` уже обрезан `max(.., 0)`, поэтому наблюдается значение до
//                               обрезки. В ACEScct-телах — отрицательная компонента линейного AP1 до кодирования;
//   4 luma_q1023_sum          — сумма round(1023 * Y') по пикселям, Y' по весам BT.709 от `stored` (в 0..1);
//   5 high_lut_weight_q255_sum — сумма round(255 * alpha) ПО ПИКСЕЛЯМ (alpha — вес верхней таблицы двойной LUT, один
//                               на ячейку 2×2, поэтому вклад ячейки — 4 × round(255 * alpha)); единица поля — пиксель,
//                               как у всех полей `*_q<N>_sum` (среднее = сумма / (255 × пикселей зоны));
//                               0 при одной таблице и в ACEScct;
//   6 edge_px                 — варп: пикселей, чья позиция выборки мозаики вышла за [0, max] и прижата к краю;
//                               без варпа всегда 0;
//   --- поля варпа (стадия `video_warp`), единица — пиксель выхода, длины — пиксели СЕНСОРА (полезной области), в
//       четвертях пикселя (`q4`); подсчёт и формулы — `video_fused_warp_summary.glsl` ---
//   7 edge_margin_q4_min      — наименьший запас от позиции выборки до края мозаики по зоне (ближайшая из четырёх границ
//                               `[0, max]` мозаики по обеим осям), не отрицательный, не больше `EDGE_MARGIN_CAP_Q4`; поле
//                               «минимум» (копится `shader_summary_min_below`); 0 — выборка на самом крае или за ним;
//   8 edge_overrun_q4_max     — наибольший вылет позиции выборки ЗА край мозаики по зоне (расстояние за ближайшей
//                               границей); поле «максимум»; 0 — вылета нет (запас и вылет вместе дают знаковый запас);
//   9 still_shift_q4_max      — наибольший сдвиг позиции выборки относительно «неподвижной камеры» (того же кадра без
//                               поворотов и без смещения ограничителя, но с тем же кропом и зумом): длина вектора
//                               разности позиций выборки; поле «максимум»; не больше `STILL_SHIFT_MAX_CAP_Q4`;
//                               0, если «неподвижная камера» не передана заголовком;
//  10 still_shift_q4_sum      — сумма сдвигов по пикселям зоны (среднее = сумма / (4 × пиксели зоны)); сдвиг ОДНОГО
//                               пикселя в сумме ограничен `STILL_SHIFT_SUM_CAP_Q4` (255,75 пикселя), чтобы сумма не
//                               переполнила `u32`; поле суммы.
// Запас `u32`: самые тяжёлые суммы — luma и сдвиг (до 1023 на пиксель) — переполняются при зоне больше ~4.19 млн
// пикселей; Rust-сторона не допускает таких сеток (`tail_summary.rs`).

// Обёртка `*_summary.comp` обязана задать `SHADER_SUMMARY_BINDING` и `SHADER_SUMMARY_FIELDS 11` до тела.
#ifndef SHADER_SUMMARY_FIELDS
#error "обёртка сводки хвоста обязана определить SHADER_SUMMARY_FIELDS 11"
#endif
#if SHADER_SUMMARY_FIELDS != 11
#error "у сводки видео-хвоста ровно 11 полей"
#endif
// Поля 7, 8, 9 копятся максимумом (7 — «минимум» в перевёрнутом виде); поля 0..=6 и 10 — суммы. Зеркало
// `VIDEO_TAIL_SUMMARY_SHADER_FIELD_KINDS` в `video/tail_summary_fields.rs` (сверяется тестом).
#define SHADER_SUMMARY_MAX_FIELD_MASK 0x380u
#include "shader_summary.glsl"

const uint VIDEO_SUMMARY_CLIPPED_PX = 0u;
const uint VIDEO_SUMMARY_CRUSHED_PX = 1u;
const uint VIDEO_SUMMARY_OVER_RANGE_PX = 2u;
const uint VIDEO_SUMMARY_OUT_OF_GAMUT_PX = 3u;
const uint VIDEO_SUMMARY_LUMA_Q1023_SUM = 4u;
const uint VIDEO_SUMMARY_HIGH_LUT_WEIGHT_Q255_SUM = 5u;
const uint VIDEO_SUMMARY_EDGE_PX = 6u;
const uint VIDEO_SUMMARY_EDGE_MARGIN_Q4_MIN = 7u;
const uint VIDEO_SUMMARY_EDGE_OVERRUN_Q4_MAX = 8u;
const uint VIDEO_SUMMARY_STILL_SHIFT_Q4_MAX = 9u;
const uint VIDEO_SUMMARY_STILL_SHIFT_Q4_SUM = 10u;

// Пределы четвертей пикселя у полей варпа (зеркало констант `video/tail_summary_fields.rs`, сверяется тестом).
// Запас до края: выше предела «не различается» (4095,75 пикселя).
const uint VIDEO_SUMMARY_EDGE_MARGIN_CAP_Q4 = 16383u;
// Вылет за край и наибольший сдвиг: предел 16383,75 пикселя (поля «максимум» не переполняются, предел — от мусора).
const uint VIDEO_SUMMARY_OVERRUN_CAP_Q4 = 65535u;
const uint VIDEO_SUMMARY_STILL_SHIFT_MAX_CAP_Q4 = 65535u;
// Вклад одного пикселя в СУММУ сдвигов: 1023 четверти (255,75 пикселя) — как у luma, чтобы зона до 4,19 млн пикселей
// не переполнила `u32`.
const uint VIDEO_SUMMARY_STILL_SHIFT_SUM_CAP_Q4 = 1023u;

// Код 1023 десятибитной картинки: значение, которое округляется до 1023 (серединa между кодами 1022 и 1023).
const float VIDEO_SUMMARY_CLIP_LEVEL = 1.0 - 0.5 / 1023.0;
// Код 0: значение, которое округляется до нуля.
const float VIDEO_SUMMARY_CRUSH_LEVEL = 0.5 / 1023.0;
// Веса яркости Y' (BT.709).
const vec3 VIDEO_SUMMARY_LUMA_WEIGHTS = vec3(0.2126, 0.7152, 0.0722);

// Подсчёты одной нити за ячейку 2×2; в сводку уходят одним сложением на поле в конце (`flush`).
struct VideoTailSummaryCounts {
    uint clipped_px;
    uint crushed_px;
    uint over_range_px;
    uint out_of_gamut_px;
    uint luma_q1023_sum;
    uint high_lut_weight_q255_sum;
    uint edge_px;
    // Наименьший запас до края мозаики среди пикселей нити (q4); без варпа остаётся пределом («запаса не измеряли»).
    uint edge_margin_q4_min;
    uint edge_overrun_q4_max;
    uint still_shift_q4_max;
    uint still_shift_q4_sum;
};

VideoTailSummaryCounts video_tail_summary_zero_counts() {
    return VideoTailSummaryCounts(
        0u, 0u, 0u, 0u, 0u, 0u, 0u, VIDEO_SUMMARY_EDGE_MARGIN_CAP_Q4, 0u, 0u, 0u);
}

// Считает один готовый пиксель выхода: клиппинг, чёрный, яркость.
void video_tail_summary_count_output(inout VideoTailSummaryCounts counts, vec3 stored) {
    if (any(greaterThanEqual(stored, vec3(VIDEO_SUMMARY_CLIP_LEVEL)))) {
        counts.clipped_px += 1u;
    }
    if (all(lessThanEqual(stored, vec3(VIDEO_SUMMARY_CRUSH_LEVEL)))) {
        counts.crushed_px += 1u;
    }
    float luma = clamp(dot(stored, VIDEO_SUMMARY_LUMA_WEIGHTS), 0.0, 1.0);
    counts.luma_q1023_sum += uint(floor(luma * 1023.0 + 0.5));
}

// Считает вклад входа в таблицу одного пикселя: `raw_shaper_coordinate` — координата шейпера ДО зажима в [0, 1],
// `working_before_clamp` — вход в рабочее пространство до обрезки в нуль.
void video_tail_summary_count_lut_input(
    inout VideoTailSummaryCounts counts,
    vec3 raw_shaper_coordinate,
    vec3 working_before_clamp
) {
    if (any(greaterThan(raw_shaper_coordinate, vec3(1.0)))) {
        counts.over_range_px += 1u;
    }
    if (any(lessThan(working_before_clamp, vec3(0.0)))) {
        counts.out_of_gamut_px += 1u;
    }
}

// Вес верхней таблицы ячейки 2×2 (0..1) -> целое 0..255, учтённое для каждого из 4 пикселей ячейки
// (все суммы `*_q<N>_sum` копятся на ПИКСЕЛЬ выхода: инструмент считает среднее как сумма / (N × пиксели зоны)).
void video_tail_summary_count_high_lut_weight(inout VideoTailSummaryCounts counts, float alpha) {
    counts.high_lut_weight_q255_sum += 4u * uint(floor(alpha * 255.0 + 0.5));
}

// Сбрасывает подсчёты нити в накопители группы (нулевые вклады пропускает `shader_summary_add`).
void video_tail_summary_flush(VideoTailSummaryCounts counts) {
    shader_summary_add(VIDEO_SUMMARY_CLIPPED_PX, counts.clipped_px);
    shader_summary_add(VIDEO_SUMMARY_CRUSHED_PX, counts.crushed_px);
    shader_summary_add(VIDEO_SUMMARY_OVER_RANGE_PX, counts.over_range_px);
    shader_summary_add(VIDEO_SUMMARY_OUT_OF_GAMUT_PX, counts.out_of_gamut_px);
    shader_summary_add(VIDEO_SUMMARY_LUMA_Q1023_SUM, counts.luma_q1023_sum);
    shader_summary_add(VIDEO_SUMMARY_HIGH_LUT_WEIGHT_Q255_SUM, counts.high_lut_weight_q255_sum);
    shader_summary_add(VIDEO_SUMMARY_EDGE_PX, counts.edge_px);
    // Поля варпа: запас — «минимум» (в буфере перевёрнут), вылет и наибольший сдвиг — «максимум», сдвиги — сумма.
    shader_summary_min_below(
        VIDEO_SUMMARY_EDGE_MARGIN_Q4_MIN, counts.edge_margin_q4_min, VIDEO_SUMMARY_EDGE_MARGIN_CAP_Q4);
    shader_summary_max(VIDEO_SUMMARY_EDGE_OVERRUN_Q4_MAX, counts.edge_overrun_q4_max);
    shader_summary_max(VIDEO_SUMMARY_STILL_SHIFT_Q4_MAX, counts.still_shift_q4_max);
    shader_summary_add(VIDEO_SUMMARY_STILL_SHIFT_Q4_SUM, counts.still_shift_q4_sum);
}
