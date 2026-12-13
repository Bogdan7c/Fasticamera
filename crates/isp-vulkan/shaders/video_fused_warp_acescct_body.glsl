// Слитый видео-ISP для ACEScct 10-bit LOG со стабилизационным варпом `WarpGrid`:
// «CleanedCellImage (RGBA16F) → 4-фазный TMU-варп 2×2 → camera_to_xyz → XYZ D50 → AP1 * scale → ACEScct».

#define FRAME_PARAMS_BINDING 1
#define WARP_GRID_BINDING 3
#include "quality_frame_params.glsl"
#include "quality_common.glsl"
#include "color_tail.glsl"

layout(set = 0, binding = 0) uniform sampler2D cleaned_cells;
#include "video_fused_output.glsl"

#include "video_fused_warp_sample.glsl"

float acescct_matrix_row(vec4 row, vec3 pixel) {
    precise float value = (row.x * pixel.x + row.y * pixel.y) + row.z * pixel.z;
    return value;
}

vec3 acescct_apply_matrix(vec4 rows[3], vec3 pixel) {
    return vec3(
        acescct_matrix_row(rows[0], pixel),
        acescct_matrix_row(rows[1], pixel),
        acescct_matrix_row(rows[2], pixel));
}

vec3 encode_acescct_pixel(vec3 camera_rgb, float exposure_scale) {
    vec3 xyz_d50 = acescct_apply_matrix(frame.camera_to_xyz, camera_rgb);
    vec3 ap1 = acescct_apply_matrix(frame.xyz_to_scene, xyz_d50) * exposure_scale;
    return color_tail_acescct_encode_vec3(ap1);
}

#ifdef SHADER_SUMMARY_BINDING
// ---- Вариант со сводкой (flight-recorder 01a). Картинка считается ТЕМИ ЖЕ выражениями, что и в `#else`; наблюдается
// только линейный AP1 до кодирования ACEScct. Поля `high_lut_weight_q255_sum` здесь всегда 0 (таблиц нет).
#include "video_tail_summary.glsl"
#include "video_fused_warp_summary.glsl"

// Копия `encode_acescct_pixel` с наблюдением линейного AP1 до кодирования: строки расчёта и возврата те же.
// `over_range_px` — какой-либо канал линейного AP1 кодируется ACEScct выше 1 (то есть линейно выше ~222.9);
// `out_of_gamut_px` — какой-либо канал линейного AP1 отрицателен (вне охвата AP1).
vec3 encode_acescct_pixel_observed(vec3 camera_rgb, float exposure_scale, inout VideoTailSummaryCounts counts) {
    vec3 xyz_d50 = acescct_apply_matrix(frame.camera_to_xyz, camera_rgb);
    vec3 ap1 = acescct_apply_matrix(frame.xyz_to_scene, xyz_d50) * exposure_scale;
    vec3 raw_code = vec3(0.0);
    for (uint channel = 0u; channel < 3u; ++channel) {
        // Только выше точки излома кодирования (ниже неё код ACEScct заведомо не больше 1).
        if (ap1[channel] > ACESCCT_CUT_LINEAR) {
            raw_code[channel] = (log2(ap1[channel]) + ACESCCT_LOG_OFFSET) / ACESCCT_LOG_SCALE;
        }
    }
    video_tail_summary_count_lut_input(counts, raw_code, ap1);
    return color_tail_acescct_encode_vec3(ap1);
}

void main() {
    uint cx = gl_GlobalInvocationID.x;
    uint cy = gl_GlobalInvocationID.y;
    uint out_cells_w = geometry.width >> 1u;
    uint out_cells_h = geometry.height >> 1u;
    // Нити вне картинки НЕ выходят раньше времени: `begin`/`end` сводки обязана вызвать вся группа (барьеры).
    bool in_range = cx < out_cells_w && cy < out_cells_h;

    shader_summary_group_begin();
    VideoTailSummaryCounts counts = video_tail_summary_zero_counts();
    if (in_range) {
        vec3 rgb00, rgb10, rgb01, rgb11;
        uvec2 valid_center;
        vec2 m00, m10, m01, m11, max_m;
        video_warp_sample_block2x2_observed(cx, cy, geometry.width, geometry.height, rgb00, rgb10, rgb01, rgb11, valid_center, m00, m10, m01, m11, max_m);
        // `edge_px`, запас до края мозаики и сдвиг от «неподвижной камеры» (поля `video_tail` + `video_warp`).
        video_warp_summary_count_block(counts, cx, cy, geometry.width, geometry.height, m00, m10, m01, m11, max_m);

        float exposure_scale = uintBitsToFloat(frame.white_policy.z);
        int ox = int(cx * 2u);
        int oy = int(cy * 2u);
        vec3 stored00 = encode_acescct_pixel_observed(rgb00, exposure_scale, counts);
        vec3 stored10 = encode_acescct_pixel_observed(rgb10, exposure_scale, counts);
        vec3 stored01 = encode_acescct_pixel_observed(rgb01, exposure_scale, counts);
        vec3 stored11 = encode_acescct_pixel_observed(rgb11, exposure_scale, counts);
        video_store_cell(ivec2(ox, oy), stored00, stored10, stored01, stored11);

        video_tail_summary_count_output(counts, stored00);
        video_tail_summary_count_output(counts, stored10);
        video_tail_summary_count_output(counts, stored01);
        video_tail_summary_count_output(counts, stored11);
    }
    video_tail_summary_flush(counts);
    shader_summary_group_end();
}
#else
void main() {
    uint cx = gl_GlobalInvocationID.x;
    uint cy = gl_GlobalInvocationID.y;
    uint out_cells_w = geometry.width >> 1u;
    uint out_cells_h = geometry.height >> 1u;
    if (cx >= out_cells_w || cy >= out_cells_h) {
        return;
    }

    vec3 rgb00, rgb10, rgb01, rgb11;
    uvec2 valid_center;
    video_warp_sample_block2x2(cx, cy, geometry.width, geometry.height, rgb00, rgb10, rgb01, rgb11, valid_center);

    float exposure_scale = uintBitsToFloat(frame.white_policy.z);
    int ox = int(cx * 2u);
    int oy = int(cy * 2u);
    vec3 stored00 = encode_acescct_pixel(rgb00, exposure_scale);
    vec3 stored10 = encode_acescct_pixel(rgb10, exposure_scale);
    vec3 stored01 = encode_acescct_pixel(rgb01, exposure_scale);
    vec3 stored11 = encode_acescct_pixel(rgb11, exposure_scale);
    video_store_cell(ivec2(ox, oy), stored00, stored10, stored01, stored11);
}
#endif
