// Общий код построения уровней 0 и 1 пирамиды яркости и гистограммы шума плиток.
//
// Одна рабочая группа 16×16 обрабатывает область 32×32 пикселя уровня 0 (= 16×16 пикселей уровня 1).
// Каждая нить вычисляет 4 пикселя уровня 0 (2×2) по 4×4 отсчётам мозаики, кладёт их в shared-память
// `s_l0[32][32]`, записывает уровень 1 (и при `#ifdef WRITE_LEVEL0` — уровень 0) и накапливает
// вторые разности для оценки шума каждой плитки.
//
// Включающий файл до `#include` определяет `uvec2 read_raw_pair(uint rx, uint ry)`.

#include "histogram_common.glsl"

// Размер группы задаётся specialization-константами 0/1: NDK Glslang 10 иначе кладёт не-SpecId
// `OpExecutionModeId LocalSizeId` с обычной константой, и Adreno 740 исполняет его с y=1.
layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;

// Паддинг `+1` исключает конфликты банков SLM на Adreno 740 при чтении вертикальных соседей.
// При WRITE_LEVEL2 уровень 2 считается напрямую из `s_l0` (без отдельного `s_l1`, экономит 1 КБ SLM).
shared float s_l0[32][33];
shared uint s_hist[256];

// Индекс плитки вдоль одной оси, точно совпадающий с целочисленным делением `TileBounds::of_cell`.
uint tile_axis_index(uint coord, uint extent, uint grid_count) {
    uint cell = (coord * grid_count) / extent;
    uint cell_end = ((cell + 1u) * extent) / grid_count;
    if (coord >= cell_end && cell + 1u < grid_count) {
        cell += 1u;
    }
    return cell;
}

#ifndef CELL_DN_L0_DIRECT
float compute_l0_cell(uint gx0, uint gy0) {
    uint rx = params.offsets.w + gx0 * 2u;
    uint ry = params.extras.x + gy0 * 2u;
    uvec2 top = read_raw_pair(rx, ry);
    uvec2 bot = read_raw_pair(rx, ry + 1u);
    uint sum = top.x + top.y + bot.x + bot.y;
    // Отрицательные значения ниже чёрного СОХРАНЯЮТСЯ (без обрезки — инвариант пирамиды).
    return float(sum) - params.black_sum_and_pad.x;
}
#endif

void record_second_diffs_for_pixel(
    uint px,
    uint py,
    uint gx,
    uint gy,
    uint l0_w,
    uint l0_h,
    uint grid_cols,
    uint grid_rows,
    bool uniform_tile,
    uint uniform_tile_idx
) {
    if (px < 1u || px > 30u || py < 1u || py > 30u) {
        return;
    }
    if (gx >= l0_w || gy >= l0_h) {
        return;
    }
    uint tile_idx = uniform_tile_idx;
    if (!uniform_tile) {
        uint col = tile_axis_index(gx, l0_w, grid_cols);
        uint row = tile_axis_index(gy, l0_h, grid_rows);
        uint tx0 = (col * l0_w) / grid_cols;
        uint tx1 = ((col + 1u) * l0_w) / grid_cols;
        uint ty0 = (row * l0_h) / grid_rows;
        uint ty1 = ((row + 1u) * l0_h) / grid_rows;
        if (gx <= tx0 || gx + 1u >= tx1 || gy <= ty0 || gy + 1u >= ty1) {
            return;
        }
        tile_idx = row * grid_cols + col;
    }
    float c = s_l0[py][px];
    float dh = abs(s_l0[py][px - 1u] - 2.0 * c + s_l0[py][px + 1u]);
    float dv = abs(s_l0[py - 1u][px] - 2.0 * c + s_l0[py + 1u][px]);
    uint bh = encode_hist_bin(dh);
    uint bv = encode_hist_bin(dv);
    if (uniform_tile) {
        atomicAdd(s_hist[bh], 1u);
        atomicAdd(s_hist[bv], 1u);
    } else {
        atomicAdd(hist.bins[tile_idx * 256u + bh], 1u);
        atomicAdd(hist.bins[tile_idx * 256u + bv], 1u);
    }
}

void main() {
    uint lx = gl_LocalInvocationID.x;
    uint ly = gl_LocalInvocationID.y;
    uint tid = ly * 16u + lx;
    s_hist[tid] = 0u;

    uint l0_w = params.level_dims.x;
    uint l0_h = params.level_dims.y;
    uint l1_w = params.level_dims.z;
    uint l1_h = params.level_dims.w;

    uint x1 = gl_GlobalInvocationID.x;
    uint y1 = gl_GlobalInvocationID.y;
    uint gx0 = x1 * 2u;
    uint gy0 = y1 * 2u;
    uint px0 = lx * 2u;
    uint py0 = ly * 2u;

    float v00 = 0.0;
    float v10 = 0.0;
    float v01 = 0.0;
    float v11 = 0.0;

    if (gx0 < l0_w && gy0 < l0_h) {
        v00 = compute_l0_cell(gx0, gy0);
        s_l0[py0][px0] = v00;
#ifdef WRITE_LEVEL0
        pyr.pixels[params.dims.w + gy0 * l0_w + gx0] = v00;
#endif
    }
    if (gx0 + 1u < l0_w && gy0 < l0_h) {
        v10 = compute_l0_cell(gx0 + 1u, gy0);
        s_l0[py0][px0 + 1u] = v10;
#ifdef WRITE_LEVEL0
        pyr.pixels[params.dims.w + gy0 * l0_w + gx0 + 1u] = v10;
#endif
    }
    if (gx0 < l0_w && gy0 + 1u < l0_h) {
        v01 = compute_l0_cell(gx0, gy0 + 1u);
        s_l0[py0 + 1u][px0] = v01;
#ifdef WRITE_LEVEL0
        pyr.pixels[params.dims.w + (gy0 + 1u) * l0_w + gx0] = v01;
#endif
    }
    if (gx0 + 1u < l0_w && gy0 + 1u < l0_h) {
        v11 = compute_l0_cell(gx0 + 1u, gy0 + 1u);
        s_l0[py0 + 1u][px0 + 1u] = v11;
#ifdef WRITE_LEVEL0
        pyr.pixels[params.dims.w + (gy0 + 1u) * l0_w + gx0 + 1u] = v11;
#endif
    }

#ifndef WRITE_LEVEL2
    float l1_val = 0.25 * (v00 + v10 + v01 + v11);
    if (x1 < l1_w && y1 < l1_h) {
        pyr.pixels[params.offsets.x + y1 * l1_w + x1] = l1_val;
    }
#endif

    barrier();

#ifdef WRITE_LEVEL2
    if ((lx & 1u) == 0u && (ly & 1u) == 0u) {
        uint x2 = x1 >> 1u;
        uint y2 = y1 >> 1u;
        uint l2_w = params.extras.y;
        uint l2_h = params.extras.z;
        if (x2 < l2_w && y2 < l2_h) {
            float l2_val = 0.0625 * (
                s_l0[py0][px0] + s_l0[py0][px0 + 1u] + s_l0[py0][px0 + 2u] + s_l0[py0][px0 + 3u]
                + s_l0[py0 + 1u][px0] + s_l0[py0 + 1u][px0 + 1u] + s_l0[py0 + 1u][px0 + 2u] + s_l0[py0 + 1u][px0 + 3u]
                + s_l0[py0 + 2u][px0] + s_l0[py0 + 2u][px0 + 1u] + s_l0[py0 + 2u][px0 + 2u] + s_l0[py0 + 2u][px0 + 3u]
                + s_l0[py0 + 3u][px0] + s_l0[py0 + 3u][px0 + 1u] + s_l0[py0 + 3u][px0 + 2u] + s_l0[py0 + 3u][px0 + 3u]
            );
            pyr.pixels[params.extras.w + y2 * l2_w + x2] = l2_val;
        }
    }
#endif

    uint grid_cols = params.offsets.y;
    uint grid_rows = params.offsets.z;
    uint wg_x0 = gl_WorkGroupID.x * 32u;
    uint wg_y0 = gl_WorkGroupID.y * 32u;

    bool uniform_tile = false;
    uint uniform_tile_idx = 0u;
    if (wg_x0 + 31u < l0_w && wg_y0 + 31u < l0_h) {
        uint col0 = tile_axis_index(wg_x0, l0_w, grid_cols);
        uint row0 = tile_axis_index(wg_y0, l0_h, grid_rows);
        uint tx0 = (col0 * l0_w) / grid_cols;
        uint tx1 = ((col0 + 1u) * l0_w) / grid_cols;
        uint ty0 = (row0 * l0_h) / grid_rows;
        uint ty1 = ((row0 + 1u) * l0_h) / grid_rows;
        if (wg_x0 + 1u > tx0 && wg_x0 + 31u < tx1 && wg_y0 + 1u > ty0 && wg_y0 + 31u < ty1) {
            uniform_tile = true;
            uniform_tile_idx = row0 * grid_cols + col0;
        }
    }

#ifdef CELL_DN_L0_DIRECT
    if ((lx & 1u) == 0u && (ly & 1u) == 0u) {
        record_second_diffs_for_pixel(px0, py0, gx0, gy0, l0_w, l0_h, grid_cols, grid_rows, uniform_tile, uniform_tile_idx);
    }
#else
    record_second_diffs_for_pixel(px0, py0, gx0, gy0, l0_w, l0_h, grid_cols, grid_rows, uniform_tile, uniform_tile_idx);
    record_second_diffs_for_pixel(px0 + 1u, py0, gx0 + 1u, gy0, l0_w, l0_h, grid_cols, grid_rows, uniform_tile, uniform_tile_idx);
    record_second_diffs_for_pixel(px0, py0 + 1u, gx0, gy0 + 1u, l0_w, l0_h, grid_cols, grid_rows, uniform_tile, uniform_tile_idx);
    record_second_diffs_for_pixel(px0 + 1u, py0 + 1u, gx0 + 1u, gy0 + 1u, l0_w, l0_h, grid_cols, grid_rows, uniform_tile, uniform_tile_idx);
#endif

    if (uniform_tile) {
        barrier();
        uint count = s_hist[tid];
        if (count != 0u) {
            atomicAdd(hist.bins[uniform_tile_idx * 256u + tid], count);
        }
    }
}
