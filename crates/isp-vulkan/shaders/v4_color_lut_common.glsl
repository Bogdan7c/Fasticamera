// Логарифмический шейпер (OCIO ALLOCATION_LG2) и входная часть рабочего пространства `W` для 3D-LUT.
//
// Включающий файл ДО `#include` задаёт `FRAME_PARAMS_BINDING`, `TONE_BASE_PARAMS_BINDING` и
// подключает `quality_frame_params.glsl` + `quality_common.glsl`. Этот файл подключает `tone_base.glsl`
// сам и не тащит весь код кривых/OKLab/сплайнов в LUT-выборочные шейдеры.
#ifndef V4_COLOR_LUT_COMMON_GLSL
#define V4_COLOR_LUT_COMMON_GLSL

#include "tone_base.glsl"

// Декодирует нормализованную координату `t ∈ [0, 1]³` обратно в линейный свет рабочего пространства `W`.
vec3 log_shaper_decode_vec3(vec3 t, float offset, float log_min, float inv_log_span) {
    vec3 log_val = log_min + clamp(t, vec3(0.0), vec3(1.0)) / inv_log_span;
    return max(exp2(log_val) - offset, vec3(0.0));
}

// Кодирует линейный свет рабочего пространства `W` в координату решётки `[0, 1]³`.
vec3 log_shaper_encode_vec3(vec3 x, float offset, float log_min, float inv_log_span) {
    vec3 shifted = max(x, vec3(0.0)) + offset;
    return clamp((log2(shifted) - log_min) * inv_log_span, vec3(0.0), vec3(1.0));
}

// Тексельная координата аппаратной выборки `sampler3D` для решётки размера `grid_size`:
// центры граничных текселей лежат на `0.5 / N` и `(N - 0.5) / N` (совпадает с `BakedColorLut::sample_trilinear`).
vec3 log_shaper_lut_uvw(vec3 entering, float offset, float log_min, float inv_log_span, float grid_size) {
    vec3 t = log_shaper_encode_vec3(entering, offset, log_min, inv_log_span);
    return (t * (grid_size - 1.0) + 0.5) / grid_size;
}

float lut_matrix_row(vec4 row, vec3 pixel) {
    precise float value = (row.x * pixel.x + row.y * pixel.y) + row.z * pixel.z;
    return value;
}

vec3 lut_apply_frame_matrix(vec4 rows[3], vec3 pixel) {
    return vec3(
        lut_matrix_row(rows[0], pixel),
        lut_matrix_row(rows[1], pixel),
        lut_matrix_row(rows[2], pixel));
}

// Переводит линейный RGB камеры во вход рабочего пространства `W` (или сжатый scene-linear для `Legacy`).
// Сдвиги строк входа взяты из `tone_base_{agx,aces,filmic}.glsl`.
vec3 lut_entering_from_camera(vec3 camera_rgb, uint tone_model) {
    vec3 xyz_d50 = lut_apply_frame_matrix(frame.camera_to_xyz, camera_rgb);
    if (tone_model == TONE_MODEL_LEGACY) {
        vec3 scene_linear = lut_apply_frame_matrix(frame.xyz_to_scene, xyz_d50);
        float power = frame.gamut_threshold_power.w;
        return color_tail_compress_gamut(
            scene_linear, frame.gamut_threshold_power.xyz, frame.gamut_scale.xyz, power, 1.0 / power);
    }
    vec3 working = tone_base_apply_matrix(TONE_BASE_FIRST_MODEL_ROW, xyz_d50);
    if (color_tail_has_nan(working)) {
        return vec3(0.0);
    }

    uint flags_row;
    uint thresh_row;
    uint scale_row;
    if (tone_model == TONE_MODEL_AGX) {
        flags_row = TONE_BASE_FIRST_MODEL_ROW + 19u;
        thresh_row = TONE_BASE_FIRST_MODEL_ROW + 15u;
        scale_row = TONE_BASE_FIRST_MODEL_ROW + 16u;
    } else if (tone_model == TONE_MODEL_ACES) {
        flags_row = TONE_BASE_FIRST_MODEL_ROW + 17u;
        thresh_row = TONE_BASE_FIRST_MODEL_ROW + 18u;
        scale_row = TONE_BASE_FIRST_MODEL_ROW + 19u;
    } else if (tone_model == TONE_MODEL_FILMIC) {
        flags_row = TONE_BASE_FIRST_MODEL_ROW + 14u;
        thresh_row = TONE_BASE_FIRST_MODEL_ROW + 10u;
        scale_row = TONE_BASE_FIRST_MODEL_ROW + 11u;
    } else {
        return max(working, vec3(0.0));
    }

    if (tone_base.rows[flags_row].x > 0.5) {
        vec4 threshold_power = tone_base.rows[thresh_row];
        vec4 scale_inverse_power = tone_base.rows[scale_row];
        return color_tail_compress_gamut(
            working, threshold_power.xyz, scale_inverse_power.xyz, threshold_power.w, scale_inverse_power.w);
    }
    return max(working, vec3(0.0));
}

#endif
