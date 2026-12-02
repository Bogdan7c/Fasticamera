// Однопроходные кандидаты демозаика для стенда видео V4 (сессия denoise 07 / 16b):
//   * Bilinear (3×3) — нижняя граница цены и качества;
//   * Hamilton–Adams (5×5, с гладким весом градиента) — направленный однопроходный эталон (US5629734A истёк);
//   * HalfResGuided — полная направленная яркость G_full + половинная цветоразность со сдвинутых решёток R/B.
//
// Дословное зеркало `isp-model::demosaic::{bilinear, hamilton_adams, half_res_guided}`: одинаковые зеркальные
// границы, гладкий вес `(d_v² + ε)/(d_h² + d_v² + 2ε)` без жёстких ветвлений и точные решётки R/B.
// Включающий файл ДО `#include` объявляет `mosaic` (readonly buffer MosaicPlane { float values[]; })
// и подключает `quality_common.glsl`.

const float DEMOSAIC_GRADIENT_EPSILON = 1e-12;

float sample_mosaic_mirrored(int x, int y) {
    uint mx = mirror_index(x, geometry.width);
    uint my = mirror_index(y, geometry.height);
    return mosaic.values[my * geometry.width + mx];
}

float demosaic_green_cross(int px, int py) {
    return 0.25 * (sample_mosaic_mirrored(px - 1, py)
        + sample_mosaic_mirrored(px + 1, py)
        + sample_mosaic_mirrored(px, py - 1)
        + sample_mosaic_mirrored(px, py + 1));
}

// Билинейная интерполяция 3×3 (полное разрешение).
vec3 demosaic_bilinear_rgb(uint ux, uint uy) {
    int x = int(ux);
    int y = int(uy);
    float centre = sample_mosaic_mirrored(x, y);
    float left = sample_mosaic_mirrored(x - 1, y);
    float right = sample_mosaic_mirrored(x + 1, y);
    float up = sample_mosaic_mirrored(x, y - 1);
    float down = sample_mosaic_mirrored(x, y + 1);

    uint channel = channel_at(ux, uy);
    if (channel == CHANNEL_RED) {
        float green = 0.25 * (left + right + up + down);
        float diag = 0.25 * (sample_mosaic_mirrored(x - 1, y - 1)
            + sample_mosaic_mirrored(x + 1, y - 1)
            + sample_mosaic_mirrored(x - 1, y + 1)
            + sample_mosaic_mirrored(x + 1, y + 1));
        return vec3(centre, green, diag);
    } else if (channel == CHANNEL_BLUE) {
        float green = 0.25 * (left + right + up + down);
        float diag = 0.25 * (sample_mosaic_mirrored(x - 1, y - 1)
            + sample_mosaic_mirrored(x + 1, y - 1)
            + sample_mosaic_mirrored(x - 1, y + 1)
            + sample_mosaic_mirrored(x + 1, y + 1));
        return vec3(diag, green, centre);
    } else {
        float horizontal = 0.5 * (left + right);
        float vertical = 0.5 * (up + down);
        return row_has_red(uy)
            ? vec3(horizontal, centre, vertical)
            : vec3(vertical, centre, horizontal);
    }
}

// Направленный зелёный Hamilton–Adams (5×5) с гладким квадратичным весом.
float demosaic_directional_green_at(uint ux, uint uy) {
    int x = int(ux);
    int y = int(uy);
    float centre = sample_mosaic_mirrored(x, y);
    if (channel_at(ux, uy) == CHANNEL_GREEN) {
        return centre;
    }

    float l1 = sample_mosaic_mirrored(x - 1, y);
    float r1 = sample_mosaic_mirrored(x + 1, y);
    float l2 = sample_mosaic_mirrored(x - 2, y);
    float r2 = sample_mosaic_mirrored(x + 2, y);

    float u1 = sample_mosaic_mirrored(x, y - 1);
    float d1 = sample_mosaic_mirrored(x, y + 1);
    float u2 = sample_mosaic_mirrored(x, y - 2);
    float d2 = sample_mosaic_mirrored(x, y + 2);

    float lap_h = 2.0 * centre - l2 - r2;
    float lap_v = 2.0 * centre - u2 - d2;

    float g_h = 0.5 * (l1 + r1) + 0.25 * lap_h;
    float g_v = 0.5 * (u1 + d1) + 0.25 * lap_v;

    float d_h = abs(l1 - r1) + abs(lap_h);
    float d_v = abs(u1 - d1) + abs(lap_v);

    float d_h2 = d_h * d_h;
    float d_v2 = d_v * d_v;
    float w_h = (d_v2 + DEMOSAIC_GRADIENT_EPSILON) / (d_h2 + d_v2 + 2.0 * DEMOSAIC_GRADIENT_EPSILON);
    return w_h * g_h + (1.0 - w_h) * g_v;
}

// Однопроходный демозаик Hamilton–Adams (5×5).
vec3 demosaic_hamilton_adams_rgb(uint ux, uint uy) {
    int x = int(ux);
    int y = int(uy);
    float centre = sample_mosaic_mirrored(x, y);
    uint channel = channel_at(ux, uy);
    float g = demosaic_directional_green_at(ux, uy);

    if (channel == CHANNEL_GREEN) {
        float l1 = sample_mosaic_mirrored(x - 1, y);
        float r1 = sample_mosaic_mirrored(x + 1, y);
        float u1 = sample_mosaic_mirrored(x, y - 1);
        float d1 = sample_mosaic_mirrored(x, y + 1);
        float c_h = g + 0.5 * ((l1 - demosaic_green_cross(x - 1, y)) + (r1 - demosaic_green_cross(x + 1, y)));
        float c_v = g + 0.5 * ((u1 - demosaic_green_cross(x, y - 1)) + (d1 - demosaic_green_cross(x, y + 1)));
        return row_has_red(uy) ? vec3(c_h, g, c_v) : vec3(c_v, g, c_h);
    }

    float nw = sample_mosaic_mirrored(x - 1, y - 1);
    float se = sample_mosaic_mirrored(x + 1, y + 1);
    float ne = sample_mosaic_mirrored(x + 1, y - 1);
    float sw = sample_mosaic_mirrored(x - 1, y + 1);

    float g_nw = demosaic_green_cross(x - 1, y - 1);
    float g_se = demosaic_green_cross(x + 1, y + 1);
    float g_ne = demosaic_green_cross(x + 1, y - 1);
    float g_sw = demosaic_green_cross(x - 1, y + 1);

    float c_nw = nw - g_nw;
    float c_se = se - g_se;
    float c_ne = ne - g_ne;
    float c_sw = sw - g_sw;

    float d_1 = abs(nw - se) + abs(2.0 * g - g_nw - g_se);
    float d_2 = abs(ne - sw) + abs(2.0 * g - g_ne - g_sw);
    float d_1_sq = d_1 * d_1;
    float d_2_sq = d_2 * d_2;
    float w_1 = (d_2_sq + DEMOSAIC_GRADIENT_EPSILON) / (d_1_sq + d_2_sq + 2.0 * DEMOSAIC_GRADIENT_EPSILON);
    float opp = g + w_1 * 0.5 * (c_nw + c_se) + (1.0 - w_1) * 0.5 * (c_ne + c_sw);

    return channel == CHANNEL_RED ? vec3(centre, g, opp) : vec3(opp, g, centre);
}

// Смещение (dx, dy) заданного канала (красный или синий) внутри ячейки CFA 2×2.
ivec2 demosaic_channel_offset_in_cell(uint target_channel) {
    if (channel_at(0u, 0u) == target_channel) return ivec2(0, 0);
    if (channel_at(1u, 0u) == target_channel) return ivec2(1, 0);
    if (channel_at(0u, 1u) == target_channel) return ivec2(0, 1);
    return ivec2(1, 1);
}

// Цветоразность C(x, y) − G_cross(x, y) в узле красного/синего ячейки (cx, cy).
float demosaic_cell_chroma_diff(ivec2 offset, int cx, int cy) {
    int cells_w = int(geometry.width / 2u);
    int cells_h = int(geometry.height / 2u);
    int ccx = clamp(cx, 0, cells_w - 1);
    int ccy = clamp(cy, 0, cells_h - 1);
    int px = ccx * 2 + offset.x;
    int py = ccy * 2 + offset.y;
    float sample_value = sample_mosaic_mirrored(px, py);
    return sample_value - demosaic_green_cross(px, py);
}

// Билинейное увеличение цветоразности со сдвинутой решётки центров 2·c + offset.
float demosaic_upsample_channel_diff(ivec2 offset, int x, int y) {
    int cells_w = int(geometry.width / 2u);
    int cells_h = int(geometry.height / 2u);

    float fx = clamp(float(x - offset.x) * 0.5, 0.0, float(cells_w - 1));
    float fy = clamp(float(y - offset.y) * 0.5, 0.0, float(cells_h - 1));

    int cx0 = int(floor(fx));
    int cy0 = int(floor(fy));
    int cx1 = min(cx0 + 1, cells_w - 1);
    int cy1 = min(cy0 + 1, cells_h - 1);
    float tx = fx - float(cx0);
    float ty = fy - float(cy0);

    float d00 = demosaic_cell_chroma_diff(offset, cx0, cy0);
    float d10 = demosaic_cell_chroma_diff(offset, cx1, cy0);
    float d01 = demosaic_cell_chroma_diff(offset, cx0, cy1);
    float d11 = demosaic_cell_chroma_diff(offset, cx1, cy1);

    float d0 = d00 + (d10 - d00) * tx;
    float d1 = d01 + (d11 - d01) * tx;
    return d0 + (d1 - d0) * ty;
}

// Демозаик «полная направленная яркость G_full + половинная цветоразность».
vec3 demosaic_half_res_guided_rgb(uint ux, uint uy) {
    int x = int(ux);
    int y = int(uy);
    float g_full = demosaic_directional_green_at(ux, uy);
    float dr = demosaic_upsample_channel_diff(demosaic_channel_offset_in_cell(CHANNEL_RED), x, y);
    float db = demosaic_upsample_channel_diff(demosaic_channel_offset_in_cell(CHANNEL_BLUE), x, y);
    return vec3(g_full + dr, g_full, g_full + db);
}
