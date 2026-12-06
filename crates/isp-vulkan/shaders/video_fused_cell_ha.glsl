// Демозаик Hamilton–Adams 5×5 по ячейкам 2×2 поверх `CleanedCellImage` (`RGBA16F`, DN 0..1024).
//
// Одна нить обрабатывает одну выходную ячейку 2×2 `(cx, cy)` (четыре пикселя `(2*cx+0..1, 2*cy+0..1)`):
// во внутренней области делает ровно 9 выборок `texelFetch` из `cleaned_cells` и раскладывает их в скаляры
// (без динамической индексации массивов, чтобы компилятор Adreno 740 не сбрасывал их в локальную память).
// На крайней рамке (1 ячейка от края `cleaned_cells`) используется зеркальный индекс `mirror_index`.
//
// Включающий файл ДО `#include` объявляет `cleaned_cells` (`uniform texture2D cleaned_cells`) и
// подключает `quality_frame_params.glsl` + `quality_common.glsl`.

const float VIDEO_HA_EPSILON = 1e-12;

float video_sample_mirrored(int mx, int my, uint mosaic_w, uint mosaic_h) {
    uint rx = mirror_index(mx, mosaic_w);
    uint ry = mirror_index(my, mosaic_h);
    vec4 cell = max(texelFetch(cleaned_cells, ivec2(int(rx >> 1u), int(ry >> 1u)), 0) * (1.0 / 1024.0), vec4(0.0));
    uint sub = ((ry & 1u) << 1u) | (rx & 1u);
    return (sub == 0u) ? cell.x
         : (sub == 1u) ? cell.y
         : (sub == 2u) ? cell.z
                       : cell.w;
}

float video_green_cross(float left, float right, float up, float down) {
    return 0.25 * (left + right + up + down);
}

// Один пиксель (5×5-крест + диагонали для R/B) из скалярных соседей — точное зеркало
// `demosaic_hamilton_adams_rgb` из `v4_demosaic_candidates.glsl`.
vec3 video_ha_pixel_from_window(
    uint channel,
    bool row_red,
    float l2, float l1, float c, float r1, float r2,
    float u2, float u1, float d1, float d2,
    float nw, float ne, float sw, float se,
    float u2_l1, float u2_r1,
    float u1_l2, float u1_r2,
    float d1_l2, float d1_r2,
    float d2_l1, float d2_r1
) {
    if (channel == CHANNEL_GREEN) {
        float gc_l = video_green_cross(l2, c, nw, sw);
        float gc_r = video_green_cross(c, r2, ne, se);
        float gc_u = video_green_cross(nw, ne, u2, c);
        float gc_d = video_green_cross(sw, se, c, d2);
        float c_h = c + 0.5 * ((l1 - gc_l) + (r1 - gc_r));
        float c_v = c + 0.5 * ((u1 - gc_u) + (d1 - gc_d));
        return row_red ? vec3(c_h, c, c_v) : vec3(c_v, c, c_h);
    }

    float lap_h = 2.0 * c - l2 - r2;
    float lap_v = 2.0 * c - u2 - d2;
    float g_h = 0.5 * (l1 + r1) + 0.25 * lap_h;
    float g_v = 0.5 * (u1 + d1) + 0.25 * lap_v;
    float d_h = abs(l1 - r1) + abs(lap_h);
    float d_v = abs(u1 - d1) + abs(lap_v);
    float d_h2 = d_h * d_h;
    float d_v2 = d_v * d_v;
    float w_h = (d_v2 + VIDEO_HA_EPSILON) / (d_h2 + d_v2 + 2.0 * VIDEO_HA_EPSILON);
    float g = w_h * g_h + (1.0 - w_h) * g_v;

    float g_nw = video_green_cross(u1_l2, u1, u2_l1, l1);
    float g_se = video_green_cross(d1, d1_r2, r1, d2_r1);
    float g_ne = video_green_cross(u1, u1_r2, u2_r1, r1);
    float g_sw = video_green_cross(d1_l2, d1, l1, d2_l1);

    float c_nw = nw - g_nw;
    float c_se = se - g_se;
    float c_ne = ne - g_ne;
    float c_sw = sw - g_sw;

    float d_1 = abs(nw - se) + abs(2.0 * g - g_nw - g_se);
    float d_2 = abs(ne - sw) + abs(2.0 * g - g_ne - g_sw);
    float d_1_sq = d_1 * d_1;
    float d_2_sq = d_2 * d_2;
    float w_1 = (d_2_sq + VIDEO_HA_EPSILON) / (d_1_sq + d_2_sq + 2.0 * VIDEO_HA_EPSILON);
    float opp = g + w_1 * 0.5 * (c_nw + c_se) + (1.0 - w_1) * 0.5 * (c_ne + c_sw);

    return channel == CHANNEL_RED ? vec3(c, g, opp) : vec3(opp, g, c);
}

vec3 video_ha_pixel_mirrored(uint ux, uint uy, uint mosaic_w, uint mosaic_h) {
    int x = int(ux);
    int y = int(uy);
    return video_ha_pixel_from_window(
        channel_at(ux, uy),
        row_has_red(uy),
        video_sample_mirrored(x - 2, y, mosaic_w, mosaic_h),
        video_sample_mirrored(x - 1, y, mosaic_w, mosaic_h),
        video_sample_mirrored(x, y, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 1, y, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 2, y, mosaic_w, mosaic_h),
        video_sample_mirrored(x, y - 2, mosaic_w, mosaic_h),
        video_sample_mirrored(x, y - 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x, y + 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x, y + 2, mosaic_w, mosaic_h),
        video_sample_mirrored(x - 1, y - 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 1, y - 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x - 1, y + 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 1, y + 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x - 1, y - 2, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 1, y - 2, mosaic_w, mosaic_h),
        video_sample_mirrored(x - 2, y - 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 2, y - 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x - 2, y + 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 2, y + 1, mosaic_w, mosaic_h),
        video_sample_mirrored(x - 1, y + 2, mosaic_w, mosaic_h),
        video_sample_mirrored(x + 1, y + 2, mosaic_w, mosaic_h)
    );
}

// Демозаик 4 пикселей ячейки `(src_cx, src_cy)` в координатах `cleaned_cells` (`clean_cw × clean_ch`).
void video_demosaic_ha_cell(
    uint src_cx,
    uint src_cy,
    uint clean_cw,
    uint clean_ch,
    out vec3 rgb00,
    out vec3 rgb10,
    out vec3 rgb01,
    out vec3 rgb11
) {
    uint ch00 = channel_at(0u, 0u);
    uint ch10 = channel_at(1u, 0u);
    uint ch01 = channel_at(0u, 1u);
    uint ch11 = channel_at(1u, 1u);
    bool row0_red = row_has_red(0u);
    bool row1_red = row_has_red(1u);

    if (src_cx >= 1u && src_cx + 1u < clean_cw && src_cy >= 1u && src_cy + 1u < clean_ch) {
        int ix = int(src_cx);
        int iy = int(src_cy);
        float s = 1.0 / 1024.0;
        vec4 c00 = max(texelFetch(cleaned_cells, ivec2(ix - 1, iy - 1), 0) * s, vec4(0.0));
        vec4 c10 = max(texelFetch(cleaned_cells, ivec2(ix,     iy - 1), 0) * s, vec4(0.0));
        vec4 c20 = max(texelFetch(cleaned_cells, ivec2(ix + 1, iy - 1), 0) * s, vec4(0.0));
        vec4 c01 = max(texelFetch(cleaned_cells, ivec2(ix - 1, iy),     0) * s, vec4(0.0));
        vec4 c11 = max(texelFetch(cleaned_cells, ivec2(ix,     iy),     0) * s, vec4(0.0));
        vec4 c21 = max(texelFetch(cleaned_cells, ivec2(ix + 1, iy),     0) * s, vec4(0.0));
        vec4 c02 = max(texelFetch(cleaned_cells, ivec2(ix - 1, iy + 1), 0) * s, vec4(0.0));
        vec4 c12 = max(texelFetch(cleaned_cells, ivec2(ix,     iy + 1), 0) * s, vec4(0.0));
        vec4 c22 = max(texelFetch(cleaned_cells, ivec2(ix + 1, iy + 1), 0) * s, vec4(0.0));

        // Пиксель (0, 0) ячейки = (2, 2) окна 6×6.
        rgb00 = video_ha_pixel_from_window(
            ch00, row0_red,
            c01.x, c01.y, c11.x, c11.y, c21.x,
            c10.x, c10.z, c11.z, c12.x,
            c00.w, c10.w, c01.w, c11.w,
            c00.y, c10.y,
            c00.z, c20.z,
            c01.z, c21.z,
            c02.y, c12.y
        );
        // Пиксель (1, 0) ячейки = (3, 2) окна 6×6.
        rgb10 = video_ha_pixel_from_window(
            ch10, row0_red,
            c01.y, c11.x, c11.y, c21.x, c21.y,
            c10.y, c10.w, c11.w, c12.y,
            c10.z, c20.z, c11.z, c21.z,
            c10.x, c20.x,
            c00.w, c20.w,
            c01.w, c21.w,
            c12.x, c22.x
        );
        // Пиксель (0, 1) ячейки = (2, 3) окна 6×6.
        rgb01 = video_ha_pixel_from_window(
            ch01, row1_red,
            c01.z, c01.w, c11.z, c11.w, c21.z,
            c10.z, c11.x, c12.x, c12.z,
            c01.y, c11.y, c02.y, c12.y,
            c00.w, c10.w,
            c01.x, c21.x,
            c02.x, c22.x,
            c02.w, c12.w
        );
        // Пиксель (1, 1) ячейки = (3, 3) окна 6×6.
        rgb11 = video_ha_pixel_from_window(
            ch11, row1_red,
            c01.w, c11.z, c11.w, c21.z, c21.w,
            c10.w, c11.y, c12.y, c12.w,
            c11.x, c21.x, c12.x, c22.x,
            c10.z, c20.z,
            c01.y, c21.y,
            c02.y, c22.y,
            c12.z, c22.z
        );
        return;
    }

    uint mw = clean_cw * 2u;
    uint mh = clean_ch * 2u;
    uint bx = src_cx * 2u;
    uint by = src_cy * 2u;
    rgb00 = video_ha_pixel_mirrored(bx,      by,      mw, mh);
    rgb10 = video_ha_pixel_mirrored(bx + 1u, by,      mw, mh);
    rgb01 = video_ha_pixel_mirrored(bx,      by + 1u, mw, mh);
    rgb11 = video_ha_pixel_mirrored(bx + 1u, by + 1u, mw, mh);
}
