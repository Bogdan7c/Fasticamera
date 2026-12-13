// Подсчёт полей варпа сводки хвоста (flight-recorder, сессия 03, стадия `video_warp` слоя `stabilization`): запас до
// края мозаики и сдвиг позиции выборки относительно «неподвижной камеры». Подключается ТОЛЬКО из тел варп-хвоста
// (`video_fused_warp_*_body.glsl`) внутри `#ifdef SHADER_SUMMARY_BINDING`, ПОСЛЕ `video_tail_summary.glsl` (структура
// `VideoTailSummaryCounts` и пределы полей) и `video_fused_warp_sample.glsl` (буфер `warp_grid`).
//
// # Единицы
// Позиции выборки `m` — индексы пикселей мозаики плоскости (как узлы сетки). Длины в поле — пиксели СЕНСОРА (полезной
// области), в четвертях (`q4`): позиция по оси умножается на «пикселей сенсора на пиксель плоскости» (1 у плоскости 1:1,
// шаг уменьшения у `AreaBox`). Шаг берётся из `warp_grid.phase_offsets`, который CPU уже кладёт для выбора фаз Байера:
// `phase_offsets.y - phase_offsets.x == 1/шаг_X` и `phase_offsets.w - phase_offsets.z == 1/шаг_Y`
// (`PlaneMapping::phase_offsets`), поэтому отдельной передачи шага не нужно.
//
// # «Неподвижная камера»
// Осевое аффинное отображение `m_неподвижной(uv) = a * uv + b`, покомпонентно, где `uv` — центр пикселя выхода в долях
// выхода `[0..1]²`, а `a`, `b` — в тех же координатах мозаики, что и узлы сетки: CPU переводит отображение
// `video_stabilization::StillReference` теми же формулами, что узлы (`video/warp_still.rs`). Слова заголовка сводки
// (`shader_summary_stage_word`): 0 = a.x, 1 = a.y, 2 = b.x, 3 = b.y (биты `float`), 4 = 1, если отображение передано
// (иначе сдвиг не считается и поля сдвига остаются нулями).

// Единственный пиксель: позиция выборки `m`, центр пикселя выхода `out_uv`, граница мозаики `max_m`.
void video_warp_summary_count_pixel(
    inout VideoTailSummaryCounts counts,
    vec2 m,
    vec2 out_uv,
    vec2 max_m,
    vec2 sensor_px_per_plane_px,
    bool still_known,
    vec2 still_scale,
    vec2 still_offset
) {
    // Выход за мозаику: ровно то же условие, по которому `video_warp_sample_mosaic_pos` прижимает позицию (`edge_px`).
    if (video_warp_position_outside_mosaic(m, max_m)) {
        counts.edge_px += 1u;
    }
    // Знаковый запас до ближайшей границы мозаики по обеим осям (отрицательный — позиция за краем), пиксели сенсора.
    vec2 margin_per_axis = min(m, max_m - m) * sensor_px_per_plane_px;
    float margin_q4 = floor(min(margin_per_axis.x, margin_per_axis.y) * 4.0 + 0.5);
    counts.edge_margin_q4_min = min(counts.edge_margin_q4_min, uint(clamp(margin_q4, 0.0, float(VIDEO_SUMMARY_EDGE_MARGIN_CAP_Q4))));
    counts.edge_overrun_q4_max = max(counts.edge_overrun_q4_max, uint(clamp(-margin_q4, 0.0, float(VIDEO_SUMMARY_OVERRUN_CAP_Q4))));
    if (still_known) {
        vec2 shift_px = (m - (still_scale * out_uv + still_offset)) * sensor_px_per_plane_px;
        uint shift_q4 = uint(min(floor(length(shift_px) * 4.0 + 0.5), float(VIDEO_SUMMARY_STILL_SHIFT_MAX_CAP_Q4)));
        counts.still_shift_q4_max = max(counts.still_shift_q4_max, shift_q4);
        counts.still_shift_q4_sum += min(shift_q4, VIDEO_SUMMARY_STILL_SHIFT_SUM_CAP_Q4);
    }
}

// Считает четыре пикселя блока 2×2 `(cx, cy)`: `edge_px`, запас, вылет и сдвиг. `m00..m11` — позиции выборки пикселей
// `(2cx, 2cy)`, `(2cx+1, 2cy)`, `(2cx, 2cy+1)`, `(2cx+1, 2cy+1)` (их отдаёт `video_warp_sample_block2x2_observed`).
void video_warp_summary_count_block(
    inout VideoTailSummaryCounts counts,
    uint cx,
    uint cy,
    uint out_w,
    uint out_h,
    vec2 m00,
    vec2 m10,
    vec2 m01,
    vec2 m11,
    vec2 max_m
) {
    if (!shader_summary_is_on) {
        return;
    }
    vec4 phases = warp_grid.phase_offsets;
    vec2 sensor_px_per_plane_px = vec2(1.0 / (phases.y - phases.x), 1.0 / (phases.w - phases.z));
    bool still_known = shader_summary_stage_word(4u) != 0u;
    vec2 still_scale = vec2(uintBitsToFloat(shader_summary_stage_word(0u)), uintBitsToFloat(shader_summary_stage_word(1u)));
    vec2 still_offset = vec2(uintBitsToFloat(shader_summary_stage_word(2u)), uintBitsToFloat(shader_summary_stage_word(3u)));

    // Центр пикселя выхода `(x, y)` в долях выхода — та же точка, для которой сетка даёт позицию выборки.
    vec2 inv_out = 1.0 / vec2(float(out_w), float(out_h));
    vec2 uv00 = (vec2(float(cx * 2u), float(cy * 2u)) + 0.5) * inv_out;
    vec2 step_x = vec2(inv_out.x, 0.0);
    vec2 step_y = vec2(0.0, inv_out.y);
    video_warp_summary_count_pixel(counts, m00, uv00, max_m, sensor_px_per_plane_px, still_known, still_scale, still_offset);
    video_warp_summary_count_pixel(counts, m10, uv00 + step_x, max_m, sensor_px_per_plane_px, still_known, still_scale, still_offset);
    video_warp_summary_count_pixel(counts, m01, uv00 + step_y, max_m, sensor_px_per_plane_px, still_known, still_scale, still_offset);
    video_warp_summary_count_pixel(counts, m11, uv00 + step_x + step_y, max_m, sensor_px_per_plane_px, still_known, still_scale, still_offset);
}
