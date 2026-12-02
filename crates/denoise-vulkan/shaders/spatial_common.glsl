// Общие функции пространственного слоя шумодава (план `denoise`, сессия 06).
//
// Двойник CPU — `denoise_model::spatial` (`cell_transform.rs`, `params.rs`).
// Включающий файл ДО `#include` определяет:
//   #define SPATIAL_FRAME_BINDING <n>
//   #define PLANE_MEANING_BINDING <m>
//   #define LENS_SHADING_MAP_BINDING <k>
#ifndef SPATIAL_COMMON_GLSL
#define SPATIAL_COMMON_GLSL

#extension GL_EXT_samplerless_texture_functions : require
#include "mosaic_plane_meaning.glsl"

const float SPATIAL_DN_SCALE = 1024.0;
const float SPATIAL_INV_DN_SCALE = 1.0 / 1024.0;
const uint SPATIAL_COUNT_SINGLE = 0u;
const uint SPATIAL_COUNT_BYTE_IMAGE = 1u;

// Uniform-блок кадра пространственного слоя (std140, 6 строк по 16 байт = 96 байт).
// Зеркало Rust: `denoise_vulkan::spatial::common_uniforms::SPATIAL_FRAME_UNIFORM_BYTES`.
layout(set = 0, binding = SPATIAL_FRAME_BINDING, std140) uniform SpatialFrame {
    // x, y — полные width/height плоскости; z — режим карты (0 = SingleFrame, 1 = CellByteImage); w — bypass (0/1).
    uvec4 extent_and_mode;
    // x — luma_strength, y — chroma_strength, z — shadow_boost, w — shadow_level.
    vec4 params_a;
    // x — detail_preserve, y — fresh_boost, z — 1/cw, w — 1/ch.
    vec4 params_b;
    // x, y — qw, qh (четверть разрешения); z, w — 1/qw, 1/qh.
    vec4 quarter_info;
    // Коэффициенты шума по 4 позициям ячейки плоскости (0,0), (1,0), (0,1), (1,1).
    vec4 noise_shot;
    vec4 noise_read;
} spatial_frame;

// Эффективное число кадров из байта `R8_UINT`: `0` («памяти нет») → `1.0`.
float spatial_decode_count_frames(uint byte_val) {
    uint code = byte_val & 0x7fu;
    float frames = (code == 0u) ? 0.0 : (0.5 + 0.5 * float(code));
    return max(frames, 1.0);
}

// Надбавка силы для свежих мест: `1 + (fresh_boost − 1) / n_eff`.
float spatial_fresh_multiplier(float n_eff, float fresh_boost) {
    return 1.0 + (fresh_boost - 1.0) / n_eff;
}

// Теневой множитель по модулю линейного сигнала `|Y|`: чётная симметрия около 0 убирает сдвиг чёрного.
float spatial_shadow_multiplier(float abs_linear_y, float shadow_boost, float shadow_level) {
    float t = clamp(abs_linear_y / shadow_level, 0.0, 1.0);
    return shadow_boost + (1.0 - shadow_boost) * t;
}

// Масштаб шума от карты накопления: `fresh_multiplier / sqrt(n_eff)`.
float spatial_count_noise_scale(float n_eff, float fresh_boost) {
    return spatial_fresh_multiplier(n_eff, fresh_boost) / sqrt(n_eff);
}

// Усиления 4 отсчётов ячейки 2×2 и уровень обрезки ОДНИМ обращением к карте виньетирования.
struct SpatialCellGains {
    vec4 gains;
    float clip_level;
};

SpatialCellGains spatial_cell_gains_and_clip(uvec2 cell) {
    uvec2 origin = cell * 2u;
    vec4 map_gains = vec4(1.0);
    bool shaded = lens_shading_enabled();
    if (shaded) {
        map_gains = lens_shading_gains(
            lens_shading_axis_cell_centre_x(origin.x),
            lens_shading_axis_cell_centre_y(origin.y));
    }
    uint c00 = plane_sample_color(origin);
    uint c10 = plane_sample_color(origin + uvec2(1u, 0u));
    uint c01 = plane_sample_color(origin + uvec2(0u, 1u));
    uint c11 = plane_sample_color(origin + uvec2(1u, 1u));
    float s00 = shaded ? map_gains[lens_shading_map_channel(c00, origin.y)] : 1.0;
    float s10 = shaded ? map_gains[lens_shading_map_channel(c10, origin.y)] : 1.0;
    float s01 = shaded ? map_gains[lens_shading_map_channel(c01, origin.y + 1u)] : 1.0;
    float s11 = shaded ? map_gains[lens_shading_map_channel(c11, origin.y + 1u)] : 1.0;
    precise float g00 = s00 * plane_meaning.white_and_gains[1u + c00];
    precise float g10 = s10 * plane_meaning.white_and_gains[1u + c10];
    precise float g01 = s01 * plane_meaning.white_and_gains[1u + c01];
    precise float g11 = s11 * plane_meaning.white_and_gains[1u + c11];
    float clip_level = (plane_meaning.layout_and_policy.y == PLANE_CLIP_UNIFORM)
        ? plane_meaning.uniform_clip.x
        : lens_shading_white_level(map_gains, plane_meaning.white_and_gains.yzw);
    return SpatialCellGains(vec4(g00, g10, g01, g11), clip_level);
}

// Усиления 4 отсчётов ячейки точно как в `plane_meaning` (PerSample если V4, PerCellCentre если front pass).
SpatialCellGains spatial_exact_cell_gains_and_clip(uvec2 cell) {
    if (plane_meaning.layout_and_policy.z != 0u) {
        return spatial_cell_gains_and_clip(cell);
    }
    uvec2 origin = cell * 2u;
    float g00 = plane_sample_gain(origin);
    float g10 = plane_sample_gain(origin + uvec2(1u, 0u));
    float g01 = plane_sample_gain(origin + uvec2(0u, 1u));
    float g11 = plane_sample_gain(origin + uvec2(1u, 1u));
    float clip_level = plane_clip_level(origin);
    return SpatialCellGains(vec4(g00, g10, g01, g11), clip_level);
}

// Прямое обратимое преобразование ячейки (p00, p10, p01, p11) → (Y, Cr, Cb, Dg).
// Без динамически индексируемых массивов ради регистров Adreno 740.
vec4 spatial_cell_to_ycc(vec4 p) {
    uint cfa = plane_meaning.layout_and_policy.x;
    float r;
    float g1;
    float g2;
    float b;
    if (cfa == 0u) {
        r = p.x; g1 = p.y; g2 = p.z; b = p.w;
    } else if (cfa == 1u) {
        r = p.y; g1 = p.x; g2 = p.w; b = p.z;
    } else if (cfa == 2u) {
        r = p.z; g1 = p.w; g2 = p.x; b = p.y;
    } else {
        r = p.w; g1 = p.z; g2 = p.y; b = p.x;
    }
    float g = 0.5 * (g1 + g2);
    float dg = 0.5 * (g1 - g2);
    float y = 0.25 * (r + g1 + g2 + b);
    float cr = r - g;
    float cb = b - g;
    return vec4(y, cr, cb, dg);
}

// Обратное преобразование (Y, Cr, Cb, Dg) → (p00, p10, p01, p11).
vec4 spatial_ycc_to_cell(vec4 ycc) {
    float y = ycc.x;
    float cr = ycc.y;
    float cb = ycc.z;
    float dg = ycc.w;
    float g = y - 0.25 * (cr + cb);
    float r = g + cr;
    float b = g + cb;
    float g1 = g + dg;
    float g2 = g - dg;
    uint cfa = plane_meaning.layout_and_policy.x;
    if (cfa == 0u) {
        return vec4(r, g1, g2, b);
    } else if (cfa == 1u) {
        return vec4(g1, r, b, g2);
    } else if (cfa == 2u) {
        return vec4(g2, b, r, g1);
    } else {
        return vec4(b, g2, g1, r);
    }
}

// Нечётное преобразование Анскомба (зеркало `denoise_model::spatial::cell_transform::odd_anscombe`).
float spatial_odd_anscombe(float y_dn, float a_dn, float b_dn) {
    if (a_dn <= 1e-12) {
        return y_dn / sqrt(max(b_dn, 1e-12));
    }
    float c = 0.375 * a_dn * a_dn + b_dn;
    float t = (2.0 / a_dn) * (sqrt(a_dn * abs(y_dn) + c) - sqrt(c));
    return (y_dn < 0.0) ? -t : ((y_dn > 0.0) ? t : 0.0);
}

// Оценка шума ячейки 2×2 в пространстве (Y, Cr, Cb, Dg) в единицах DN.
struct SpatialCellYccNoise {
    float a_y_dn;
    float b_y_dn;
    float sigma_y_dn;
    float sigma_cr_dn;
    float sigma_cb_dn;
    float sigma_dg_dn;
};

SpatialCellYccNoise spatial_cell_ycc_noise(vec4 p_dn, vec4 gains) {
    vec4 a = SPATIAL_DN_SCALE * gains * spatial_frame.noise_shot;
    vec4 b = (SPATIAL_DN_SCALE * SPATIAL_DN_SCALE) * gains * gains * spatial_frame.noise_read;
    vec4 var = a * abs(p_dn) + b;

    uint cfa = plane_meaning.layout_and_policy.x;
    float vr;
    float vg1;
    float vg2;
    float vb;
    if (cfa == 0u) {
        vr = var.x; vg1 = var.y; vg2 = var.z; vb = var.w;
    } else if (cfa == 1u) {
        vr = var.y; vg1 = var.x; vg2 = var.w; vb = var.z;
    } else if (cfa == 2u) {
        vr = var.z; vg1 = var.w; vg2 = var.x; vb = var.y;
    } else {
        vr = var.w; vg1 = var.z; vg2 = var.y; vb = var.x;
    }

    float a_y_dn = 0.0625 * (a.x + a.y + a.z + a.w);
    float b_y_dn = 0.0625 * (b.x + b.y + b.z + b.w);
    float sigma_y_dn = sqrt(max(0.0625 * (var.x + var.y + var.z + var.w), 1e-12));
    float var_g_mean = 0.25 * (vg1 + vg2);
    float sigma_cr_dn = sqrt(max(vr + var_g_mean, 1e-12));
    float sigma_cb_dn = sqrt(max(vb + var_g_mean, 1e-12));
    float sigma_dg_dn = sqrt(max(var_g_mean, 1e-12));
    return SpatialCellYccNoise(a_y_dn, b_y_dn, sigma_y_dn, sigma_cr_dn, sigma_cb_dn, sigma_dg_dn);
}

#endif
