// Слитый видео-ISP `16b`: «CleanedCellImage (2×2 ячейки, RGBA16F) → Hamilton–Adams 5×5 + двойная 3D-LUT»
// в `A2B10G10R10_UNORM` (или совместимую storage-картинку).
//
// Одна нить обрабатывает одну ячейку `2×2` (`4` выходных пикселя): 9 выборок `texelFetch`, один расчёт
// собственного белого `L` по центру ячейки и 4 выборки двойной 3D-LUT (без промежуточных плоскостей `f32`).
// `frame.output_origin`: `xy` — позиция левого верхнего пикселя выхода в `valid_area`; `zw` — размер
// `cleaned_cells` в ячейках. `geometry.pass_mode` — смещение кропа/стабилизатора внутри `cleaned_cells`
// (`(crop_cy << 16) | crop_cx`).

#define FRAME_PARAMS_BINDING 1
#define TONE_BASE_PARAMS_BINDING 3
#define LENS_SHADING_MAP_BINDING 4
#define COLOR_LUT_LOW_BINDING 5
#define COLOR_LUT_HIGH_BINDING 6
#include "quality_frame_params.glsl"
#include "quality_common.glsl"

layout(set = 0, binding = 0) uniform texture2D cleaned_cells;
#include "video_fused_output.glsl"

#include "video_fused_cell_ha.glsl"
#include "v4_lut_sample_dual.glsl"

float video_cell_white_level(uvec2 valid_cell_origin) {
    vec4 map_gains = vec4(1.0);
    if (lens_shading_enabled()) {
        map_gains = lens_shading_gains(
            lens_shading_axis_cell_centre_x(valid_cell_origin.x),
            lens_shading_axis_cell_centre_y(valid_cell_origin.y));
    }
    return max(lens_shading_white_level(map_gains, tone_base_white_balance()), 1.0);
}

vec3 video_encode_lut_pixel(
    vec3 camera_rgb,
    uint tone_model,
    float offset,
    float log_min,
    float inv_log_span,
    float grid_size,
    float alpha,
    bool use_dual
) {
    vec3 entering = lut_entering_from_camera(camera_rgb, tone_model);
    vec3 uvw = log_shaper_lut_uvw(entering, offset, log_min, inv_log_span, grid_size);
    vec3 low_out = texture(color_lut_low, uvw).rgb;
    if (!use_dual) {
        return low_out;
    }
    vec3 high_out = texture(color_lut_high, uvw).rgb;
    return mix(low_out, high_out, alpha);
}

#ifdef SHADER_SUMMARY_BINDING
// ---- Вариант со сводкой (flight-recorder 01a). Картинка считается ТЕМИ ЖЕ выражениями, что и в `#else`: наблюдаются
// только промежуточные значения (`entering`, координата шейпера, вход в рабочее пространство); итоговые строки
// `low_out` / `mix(low_out, high_out, alpha)` и запись ячейки не тронуты.
#include "video_tail_summary.glsl"

// Вход в рабочее пространство ДО обрезки в нуль — для счёта `out_of_gamut_px` (см. `video_tail_summary.glsl`).
// Повторяет только начало `lut_entering_from_camera`; сами `entering`/`uvw` берутся из неё же.
vec3 video_working_before_clamp(vec3 camera_rgb, uint tone_model) {
    vec3 xyz_d50 = lut_apply_frame_matrix(frame.camera_to_xyz, camera_rgb);
    if (tone_model == TONE_MODEL_LEGACY) {
        return lut_apply_frame_matrix(frame.xyz_to_scene, xyz_d50);
    }
    return tone_base_apply_matrix(TONE_BASE_FIRST_MODEL_ROW, xyz_d50);
}

// Копия `video_encode_lut_pixel` с наблюдением входа; возвращаемые строки те же.
vec3 video_encode_lut_pixel_observed(
    vec3 camera_rgb,
    uint tone_model,
    float offset,
    float log_min,
    float inv_log_span,
    float grid_size,
    float alpha,
    bool use_dual,
    inout VideoTailSummaryCounts counts
) {
    vec3 entering = lut_entering_from_camera(camera_rgb, tone_model);
    vec3 uvw = log_shaper_lut_uvw(entering, offset, log_min, inv_log_span, grid_size);
    // Координата шейпера до зажима в [0, 1]: то же выражение, что в `log_shaper_encode_vec3`, без `clamp`.
    vec3 raw_shaper_coordinate = (log2(max(entering, vec3(0.0)) + offset) - log_min) * inv_log_span;
    video_tail_summary_count_lut_input(counts, raw_shaper_coordinate, video_working_before_clamp(camera_rgb, tone_model));
    vec3 low_out = texture(color_lut_low, uvw).rgb;
    if (!use_dual) {
        return low_out;
    }
    vec3 high_out = texture(color_lut_high, uvw).rgb;
    return mix(low_out, high_out, alpha);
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
        uint crop_cx = geometry.pass_mode & 0xFFFFu;
        uint crop_cy = geometry.pass_mode >> 16u;
        uint clean_cw = frame.output_origin.z;
        uint clean_ch = frame.output_origin.w;

        vec3 rgb00;
        vec3 rgb10;
        vec3 rgb01;
        vec3 rgb11;
        video_demosaic_ha_cell(cx + crop_cx, cy + crop_cy, clean_cw, clean_ch, rgb00, rgb10, rgb01, rgb11);

        uint tone_model = lut_tone_model();
        float offset = geometry.pass_parameters.x;
        float log_min = log2(offset);
        float inv_log_span = geometry.pass_parameters.y;
        float grid_size = float(textureSize(color_lut_low, 0).x);
        bool use_dual = geometry.pass_parameters.w > 0.0;

        float alpha = 0.0;
        if (use_dual) {
            uvec2 valid_cell_origin = frame.output_origin.xy + uvec2(cx * 2u, cy * 2u);
            float white_level = video_cell_white_level(valid_cell_origin);
            alpha = clamp((log2(white_level) - geometry.pass_parameters.z) * geometry.pass_parameters.w, 0.0, 1.0);
        }

        int ox = int(cx * 2u);
        int oy = int(cy * 2u);
        vec3 stored00 = video_encode_lut_pixel_observed(rgb00, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual, counts);
        vec3 stored10 = video_encode_lut_pixel_observed(rgb10, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual, counts);
        vec3 stored01 = video_encode_lut_pixel_observed(rgb01, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual, counts);
        vec3 stored11 = video_encode_lut_pixel_observed(rgb11, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual, counts);
        video_store_cell(ivec2(ox, oy), stored00, stored10, stored01, stored11);

        video_tail_summary_count_output(counts, stored00);
        video_tail_summary_count_output(counts, stored10);
        video_tail_summary_count_output(counts, stored01);
        video_tail_summary_count_output(counts, stored11);
        if (use_dual) {
            video_tail_summary_count_high_lut_weight(counts, alpha);
        }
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

    uint crop_cx = geometry.pass_mode & 0xFFFFu;
    uint crop_cy = geometry.pass_mode >> 16u;
    uint clean_cw = frame.output_origin.z;
    uint clean_ch = frame.output_origin.w;

    vec3 rgb00;
    vec3 rgb10;
    vec3 rgb01;
    vec3 rgb11;
    video_demosaic_ha_cell(cx + crop_cx, cy + crop_cy, clean_cw, clean_ch, rgb00, rgb10, rgb01, rgb11);

    uint tone_model = lut_tone_model();
    float offset = geometry.pass_parameters.x;
    float log_min = log2(offset);
    float inv_log_span = geometry.pass_parameters.y;
    float grid_size = float(textureSize(color_lut_low, 0).x);
    bool use_dual = geometry.pass_parameters.w > 0.0;

    float alpha = 0.0;
    if (use_dual) {
        uvec2 valid_cell_origin = frame.output_origin.xy + uvec2(cx * 2u, cy * 2u);
        float white_level = video_cell_white_level(valid_cell_origin);
        alpha = clamp((log2(white_level) - geometry.pass_parameters.z) * geometry.pass_parameters.w, 0.0, 1.0);
    }

    int ox = int(cx * 2u);
    int oy = int(cy * 2u);
    vec3 stored00 = video_encode_lut_pixel(rgb00, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual);
    vec3 stored10 = video_encode_lut_pixel(rgb10, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual);
    vec3 stored01 = video_encode_lut_pixel(rgb01, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual);
    vec3 stored11 = video_encode_lut_pixel(rgb11, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual);
    video_store_cell(ivec2(ox, oy), stored00, stored10, stored01, stored11);
}
#endif
