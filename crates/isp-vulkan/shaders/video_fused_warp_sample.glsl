// Билинейная выборка 4-фазной очищенной мозаики `cleaned_cells` (`RGBA16F`, DN 0..1024)
// по 2D-сетке варпа `WarpGridBuffer` (сессия `07` плана `video`).
//
// Одна нить обрабатывает один выходной блок `2×2` `(cx, cy)` (как `video_fused_ha_*`):
// 4 узла сетки `WarpGrid` и якорь `valid_pixel` считаются ОДИН РАЗ на блок `2×2`,
// а для каждого из 4 пикселей делаются 4 аппаратных выборки TMU по фазам Bayer `(0,0),(1,0),(0,1),(1,1)`.
//
// Включающий файл ДО `#include` объявляет `WARP_GRID_BINDING`, `uniform sampler2D cleaned_cells`
// и подключает `quality_frame_params.glsl` + `quality_common.glsl`.

layout(set = 0, binding = WARP_GRID_BINDING, std430) readonly buffer WarpGridBuffer {
    // x = cols (>=2), y = rows (>=2), z = active_cw, w = active_ch
    uvec4 grid_info;
    // x = cell_origin_x_in_valid, y = cell_origin_y_in_valid, z = valid_w, w = valid_h
    vec4 origin_valid;
    // Где в индексах пикселей мозаики лежат фазы Байера внутри ячейки: x = фаза 0 по X, y = фаза 1 по X,
    // z = фаза 0 по Y, w = фаза 1 по Y. У плоскости 1:1 это (0, 1, 0, 1); у уменьшенной `AreaBox` с шагом `s`
    // фазы сведены к центру ячейки: (0.5 - 0.5/s, 0.5 + 0.5/s) (`PlaneMapping::phase_offsets`).
    vec4 phase_offsets;
    // Узлы сетки [mx_cell_mosaic, my_cell_mosaic] в порядке строк (rows * cols).
    vec2 nodes[];
} warp_grid;

void video_warp_block2x2_positions(
    uint cx,
    uint cy,
    uint out_w,
    uint out_h,
    out vec2 m00,
    out vec2 m10,
    out vec2 m01,
    out vec2 m11,
    out vec2 m_center
) {
    // Центр блока `2×2` в координатах выхода `[0..1]²` (границы пикселей: +0.5, +1.5 -> центр +1.0).
    float u_c = float(cx * 2u + 1u) / float(out_w);
    float v_c = float(cy * 2u + 1u) / float(out_h);

    uint cols = warp_grid.grid_info.x;
    uint rows = warp_grid.grid_info.y;
    float gu = clamp(u_c, 0.0, 1.0) * float(cols - 1u);
    float gv = clamp(v_c, 0.0, 1.0) * float(rows - 1u);
    uint x0 = min(uint(floor(gu)), cols - 2u);
    uint y0 = min(uint(floor(gv)), rows - 2u);
    float fx = gu - float(x0);
    float fy = gv - float(y0);

    uint i00 = y0 * cols + x0;
    vec2 p00 = warp_grid.nodes[i00];
    vec2 p10 = warp_grid.nodes[i00 + 1u];
    vec2 p01 = warp_grid.nodes[i00 + cols];
    vec2 p11 = warp_grid.nodes[i00 + cols + 1u];

    vec2 top = mix(p00, p10, fx);
    vec2 bot = mix(p01, p11, fx);
    m_center = mix(top, bot, fy);

    // Точные локальные производные билинейного поля по 1 выходному пикселю.
    vec2 dm_dx = mix(p10 - p00, p11 - p01, fy) * (float(cols - 1u) / float(out_w));
    vec2 dm_dy = mix(p01 - p00, p11 - p10, fx) * (float(rows - 1u) / float(out_h));

    m00 = m_center - 0.5 * dm_dx - 0.5 * dm_dy;
    m10 = m00 + dm_dx;
    m01 = m00 + dm_dy;
    m11 = m10 + dm_dy;
}

uvec2 video_warp_valid_pixel(vec2 m_pos) {
    vec2 valid_f = warp_grid.origin_valid.xy + m_pos;
    return uvec2(clamp(round(valid_f), vec2(0.0), warp_grid.origin_valid.zw - 1.0));
}

vec3 video_warp_sample_mosaic_pos(
    vec2 m_pos,
    vec2 inv_cap,
    vec2 max_m,
    vec2 max_c,
    uint cfa_code
) {
    float mx = clamp(m_pos.x, 0.0, max_m.x);
    float my = clamp(m_pos.y, 0.0, max_m.y);

    // Ячейку фазы `p` ищем там, где эта фаза действительно лежит (при шаге 1 это прежние `mx / 2` и `(mx - 1) / 2`).
    float cx0 = clamp((mx - warp_grid.phase_offsets.x) * 0.5, 0.0, max_c.x);
    float cx1 = clamp((mx - warp_grid.phase_offsets.y) * 0.5, 0.0, max_c.x);
    float cy0 = clamp((my - warp_grid.phase_offsets.z) * 0.5, 0.0, max_c.y);
    float cy1 = clamp((my - warp_grid.phase_offsets.w) * 0.5, 0.0, max_c.y);

    float s = 1.0 / 1024.0;
    float s00 = max(texture(cleaned_cells, vec2(cx0 + 0.5, cy0 + 0.5) * inv_cap).x * s, 0.0);
    float s10 = max(texture(cleaned_cells, vec2(cx1 + 0.5, cy0 + 0.5) * inv_cap).y * s, 0.0);
    float s01 = max(texture(cleaned_cells, vec2(cx0 + 0.5, cy1 + 0.5) * inv_cap).z * s, 0.0);
    float s11 = max(texture(cleaned_cells, vec2(cx1 + 0.5, cy1 + 0.5) * inv_cap).w * s, 0.0);

    float dx = 1.0 - 4.0 * abs(fract((mx + 1.0) * 0.5) - 0.5);
    float dy = 1.0 - 4.0 * abs(fract((my + 1.0) * 0.5) - 0.5);

    if (cfa_code == 0u) {
        float w_gb = clamp(0.5 + 0.25 * (dy - dx), 0.0, 1.0);
        return vec3(s00, mix(s01, s10, w_gb), s11);
    } else if (cfa_code == 3u) {
        float w_gb = clamp(0.5 + 0.25 * (dy - dx), 0.0, 1.0);
        return vec3(s11, mix(s01, s10, w_gb), s00);
    } else if (cfa_code == 1u) {
        float w_gr = clamp(0.5 + 0.25 * (dx + dy), 0.0, 1.0);
        return vec3(s10, mix(s11, s00, w_gr), s01);
    } else {
        float w_gr = clamp(0.5 + 0.25 * (dx + dy), 0.0, 1.0);
        return vec3(s01, mix(s11, s00, w_gr), s10);
    }
}

void video_warp_sample_block2x2(
    uint cx,
    uint cy,
    uint out_w,
    uint out_h,
    out vec3 rgb00,
    out vec3 rgb10,
    out vec3 rgb01,
    out vec3 rgb11,
    out uvec2 valid_center
) {
    vec2 m00, m10, m01, m11, m_center;
    video_warp_block2x2_positions(cx, cy, out_w, out_h, m00, m10, m01, m11, m_center);

    vec2 max_m = vec2(float(warp_grid.grid_info.z * 2u - 1u), float(warp_grid.grid_info.w * 2u - 1u));
    vec2 max_c = vec2(float(warp_grid.grid_info.z - 1u), float(warp_grid.grid_info.w - 1u));
    vec2 inv_cap = 1.0 / vec2(textureSize(cleaned_cells, 0));
    uint cfa_code = geometry.cfa_code;

    valid_center = video_warp_valid_pixel(clamp(m_center, vec2(0.0), max_m));
    rgb00 = video_warp_sample_mosaic_pos(m00, inv_cap, max_m, max_c, cfa_code);
    rgb10 = video_warp_sample_mosaic_pos(m10, inv_cap, max_m, max_c, cfa_code);
    rgb01 = video_warp_sample_mosaic_pos(m01, inv_cap, max_m, max_c, cfa_code);
    rgb11 = video_warp_sample_mosaic_pos(m11, inv_cap, max_m, max_c, cfa_code);
}

#ifdef SHADER_SUMMARY_BINDING
// Только для варианта со сводкой (flight-recorder 01a). Допуск на шум `f32` при проверке «за краем мозаики», в индексах
// пикселей мозаики (1/128 пикселя). Позиция, лежащая НА границе по построению (окно ровно впритык к краю сенсора,
// масштаб 1:1), приходит из сетки с шумом округления порядка 1e-7 (у правого края 4K — до 5e-4); без допуска такой
// шум принимался бы за выход за край и красил в `edge_px` целый столбец кадра. Прижатие позиции при этом смещает её
// не больше допуска — на картинке это не видно. Зеркало `EDGE_TOLERANCE_MOSAIC_PX` в тесте
// `video_tail_summary_warp.rs`.
const float VIDEO_WARP_EDGE_TOLERANCE = 1.0 / 128.0;

// Вышла ли позиция выборки мозаики за допустимый диапазон `[0, max_m]` (тот самый, в который
// `video_warp_sample_mosaic_pos` её прижимает) больше, чем на допуск `VIDEO_WARP_EDGE_TOLERANCE`.
bool video_warp_position_outside_mosaic(vec2 m_pos, vec2 max_m) {
    return any(lessThan(m_pos, vec2(-VIDEO_WARP_EDGE_TOLERANCE)))
        || any(greaterThan(m_pos, max_m + VIDEO_WARP_EDGE_TOLERANCE));
}

// Копия `video_warp_sample_block2x2` (те же вызовы и выражения, цвет не меняется), которая дополнительно отдаёт позиции
// выборки четырёх пикселей блока 2×2 и границу мозаики `max_m`: по ним `video_fused_warp_summary.glsl` считает `edge_px`,
// запас до края и сдвиг относительно «неподвижной камеры».
void video_warp_sample_block2x2_observed(
    uint cx,
    uint cy,
    uint out_w,
    uint out_h,
    out vec3 rgb00,
    out vec3 rgb10,
    out vec3 rgb01,
    out vec3 rgb11,
    out uvec2 valid_center,
    out vec2 m00,
    out vec2 m10,
    out vec2 m01,
    out vec2 m11,
    out vec2 max_m
) {
    vec2 m_center;
    video_warp_block2x2_positions(cx, cy, out_w, out_h, m00, m10, m01, m11, m_center);

    max_m = vec2(float(warp_grid.grid_info.z * 2u - 1u), float(warp_grid.grid_info.w * 2u - 1u));
    vec2 max_c = vec2(float(warp_grid.grid_info.z - 1u), float(warp_grid.grid_info.w - 1u));
    vec2 inv_cap = 1.0 / vec2(textureSize(cleaned_cells, 0));
    uint cfa_code = geometry.cfa_code;

    valid_center = video_warp_valid_pixel(clamp(m_center, vec2(0.0), max_m));
    rgb00 = video_warp_sample_mosaic_pos(m00, inv_cap, max_m, max_c, cfa_code);
    rgb10 = video_warp_sample_mosaic_pos(m10, inv_cap, max_m, max_c, cfa_code);
    rgb01 = video_warp_sample_mosaic_pos(m01, inv_cap, max_m, max_c, cfa_code);
    rgb11 = video_warp_sample_mosaic_pos(m11, inv_cap, max_m, max_c, cfa_code);
}
#endif
