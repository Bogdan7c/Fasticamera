// Общие функции опорной памяти временного слоя (`MemoryForm::Anchored`, сессия 05c).
//
// Двойник CPU — `denoise_model::anchored` (`count_byte`, `sampler`, `driver`).
// * Память и текущий кадр хранятся по ячейкам 2×2 в `RGBA16F` в единицах DN (`DN_SCALE = 1024.0`):
//   каналы x, y, z, w = позиции квадрата (0,0), (1,0), (0,1), (1,1).
// * Карта счёта — `R8_UINT` (1 байт на ячейку 2×2): 0 = памяти нет; биты 0..6 = `q ∈ 1..=127`
//   (`frames = 0.5 + 0.5 * q`), бит 7 = метка насыщения.
// * Чтение из `RGBA16F` по дробным координатам — аппаратный TMU (`sampler2D`, линейная фильтрация
//   и `CLAMP_TO_EDGE`): `Nearest` (`texelFetch`), `Bilinear` (1 `textureLod`), `CatmullRom` (`CR5`,
//   5 аппаратных `textureLod`).
//
// Включающий файл ДО `#include` определяет:
//   #define TEMPORAL_ANCHOR_FRAME_BINDING <n>
// и, если нужен доступ к усилению/обрезке плоскости (`pack`, `restart`, `output`), определяет:
//   #define TEMPORAL_ANCHOR_NEEDS_PLANE_MEANING
//   #define PLANE_MEANING_BINDING <m>
//   #define LENS_SHADING_MAP_BINDING <k>
#ifndef TEMPORAL_ANCHOR_COMMON_GLSL
#define TEMPORAL_ANCHOR_COMMON_GLSL

#extension GL_EXT_samplerless_texture_functions : require

#ifdef TEMPORAL_ANCHOR_NEEDS_PLANE_MEANING
#include "mosaic_plane_meaning.glsl"
#endif

const float TEMPORAL_DN_SCALE = 1024.0;
const float TEMPORAL_INV_DN_SCALE = 1.0 / 1024.0;
const float TEMPORAL_MAX_ENCODABLE_COUNT = 64.0;
const uint TEMPORAL_COUNT_MASK = 0x7fu;
const uint TEMPORAL_SATURATION_BIT = 0x80u;

const uint TEMPORAL_SAMPLER_NEAREST = 0u;
const uint TEMPORAL_SAMPLER_BILINEAR = 1u;
const uint TEMPORAL_SAMPLER_CATMULL_ROM = 2u;

// Uniform-блок кадра опорной памяти (std140, 12 строк по 16 байт = 192 байта).
// Зеркало Rust: `denoise_vulkan::anchored::uniforms::ANCHORED_FRAME_UNIFORM_BYTES`.
layout(set = 0, binding = TEMPORAL_ANCHOR_FRAME_BINDING, std140) uniform AnchoredFrame {
    // x, y — полные ширина/высота плоскости; z, w — целый сдвиг окна якоря в ячейках (int битово в uint).
    uvec4 extent_and_shift;
    // x, y — 1/cw, 1/ch; z — exposure_ratio (r); w — 1/r.
    vec4 inv_cell_and_exposure;
    // x — предел накопления (≤ 64); y — порог насыщения в DN (sat * 1024); z — сила; w — строгость.
    vec4 params;
    // x — множитель строгости в тенях; y — уровень теней; z — порог насыщения линейный (0,99); w — 0.
    vec4 shadow_params;
    // Коэффициенты шума по 4 позициям ячейки плоскости (0,0), (1,0), (0,1), (1,1).
    vec4 noise_shot;
    vec4 noise_read;
    // Гомография «якорь → текущий кадр» (строки 3×3, w = 0).
    vec4 anchor_to_frame_row0;
    vec4 anchor_to_frame_row1;
    vec4 anchor_to_frame_row2;
    // Гомография «текущий кадр → якорь» (строки 3×3, w = 0).
    vec4 frame_to_anchor_row0;
    vec4 frame_to_anchor_row1;
    vec4 frame_to_anchor_row2;
} anchor_frame;

// Закодировать счёт и метку насыщения в байт `R8_UINT` (`denoise_model::anchored::ByteCount::encode`).
uint temporal_encode_count_byte(float frames, bool saturated) {
    if (!(frames > 0.0)) {
        return 0u;
    }
    float clamped = clamp(frames, 1.0, TEMPORAL_MAX_ENCODABLE_COUNT);
    uint code = uint(clamp(floor(2.0 * clamped - 0.5), 1.0, 127.0));
    return saturated ? (code | TEMPORAL_SATURATION_BIT) : code;
}

// Число кадров из байта (`0.0`, если памяти нет).
float temporal_decode_count_frames(uint byte_val) {
    uint code = byte_val & TEMPORAL_COUNT_MASK;
    return (code == 0u) ? 0.0 : (0.5 + 0.5 * float(code));
}

// Насыщена ли ячейка по байту счёта.
bool temporal_decode_count_saturated(uint byte_val) {
    return (byte_val & TEMPORAL_COUNT_MASK) != 0u && (byte_val & TEMPORAL_SATURATION_BIT) != 0u;
}

// Проективный перенос центра ячейки `cell` через гомографию в индексную координату `(u, v)` сетки
// ячеек `cell_extent`. Возвращает `false`, если точка за горизонтом (`w ≤ 0`) или вне `[0, cw−1]×[0, ch−1]`.
bool temporal_anchor_project(vec4 row0, vec4 row1, vec4 row2, ivec2 cell, ivec2 cell_extent, out vec2 uv) {
    vec2 pt = vec2(cell) * 2.0 + vec2(1.0);
    float w = row2.x * pt.x + row2.y * pt.y + row2.z;
    if (!(w > 0.0)) {
        uv = vec2(-1.0);
        return false;
    }
    float mx = (row0.x * pt.x + row0.y * pt.y + row0.z) / w;
    float my = (row1.x * pt.x + row1.y * pt.y + row1.z) / w;
    uv = (vec2(mx, my) - vec2(1.0)) * 0.5;
    vec2 limit = vec2(cell_extent - ivec2(1));
    return uv.x >= 0.0 && uv.x <= limit.x && uv.y >= 0.0 && uv.y <= limit.y;
}

// 5-точечная билинейная выборка Catmull–Rom (`CR5`) через аппаратный TMU.
vec4 temporal_sample_cr5(sampler2D tex, vec2 uv, vec2 inv_cell_size) {
    vec2 base = floor(uv);
    vec2 f = uv - base;
    vec2 f2 = f * f;
    vec2 f3 = f2 * f;
    vec2 w0 = 0.5 * (-f3 + 2.0 * f2 - f);
    vec2 w1 = 0.5 * (3.0 * f3 - 5.0 * f2 + 2.0);
    vec2 w2 = 0.5 * (-3.0 * f3 + 4.0 * f2 + f);
    vec2 w3 = 0.5 * (f3 - f2);
    vec2 w12 = w1 + w2;
    vec2 off12 = w2 / w12;
    vec2 tc0 = (base - 0.5) * inv_cell_size;
    vec2 tc12 = (base + off12 + 0.5) * inv_cell_size;
    vec2 tc3 = (base + 2.5) * inv_cell_size;
    float wt = w12.x * w0.y;
    float wl = w0.x * w12.y;
    float wm = w12.x * w12.y;
    float wr = w3.x * w12.y;
    float wb = w12.x * w3.y;
    vec4 acc = wt * textureLod(tex, vec2(tc12.x, tc0.y), 0.0)
             + wl * textureLod(tex, vec2(tc0.x, tc12.y), 0.0)
             + wm * textureLod(tex, vec2(tc12.x, tc12.y), 0.0)
             + wr * textureLod(tex, vec2(tc3.x, tc12.y), 0.0)
             + wb * textureLod(tex, vec2(tc12.x, tc3.y), 0.0);
    return acc / (wt + wl + wm + wr + wb);
}

// Выборка `RGBA16F` по способу `sampler_mode` (specialization constant 2).
vec4 temporal_anchor_sample(sampler2D tex, vec2 uv, ivec2 cell_extent, vec2 inv_cell_size, uint sampler_mode) {
    if (sampler_mode == TEMPORAL_SAMPLER_NEAREST) {
        ivec2 p = clamp(ivec2(floor(uv + vec2(0.5))), ivec2(0), cell_extent - ivec2(1));
        return texelFetch(tex, p, 0);
    }
    if (sampler_mode == TEMPORAL_SAMPLER_BILINEAR) {
        return textureLod(tex, (uv + vec2(0.5)) * inv_cell_size, 0.0);
    }
    return temporal_sample_cr5(tex, uv, inv_cell_size);
}

// Побитовое ИЛИ флагов недоверия по следу выборки (`denoise_model::anchored::sample_flags_footprint`).
uint temporal_anchor_flags_footprint(utexture2D flags_tex, vec2 uv, ivec2 cell_extent, uint sampler_mode) {
    ivec2 max_coord = cell_extent - ivec2(1);
    if (sampler_mode == TEMPORAL_SAMPLER_NEAREST) {
        ivec2 p = clamp(ivec2(floor(uv + vec2(0.5))), ivec2(0), max_coord);
        return texelFetch(flags_tex, p, 0).r;
    }
    ivec2 b = ivec2(floor(uv));
    vec2 f = uv - vec2(b);
    uint mask = texelFetch(flags_tex, clamp(b, ivec2(0), max_coord), 0).r;
    if (f.x > 1e-6) {
        mask |= texelFetch(flags_tex, clamp(b + ivec2(1, 0), ivec2(0), max_coord), 0).r;
    }
    if (f.y > 1e-6) {
        mask |= texelFetch(flags_tex, clamp(b + ivec2(0, 1), ivec2(0), max_coord), 0).r;
    }
    if (f.x > 1e-6 && f.y > 1e-6) {
        mask |= texelFetch(flags_tex, clamp(b + ivec2(1, 1), ivec2(0), max_coord), 0).r;
    }
    return mask;
}

#ifdef TEMPORAL_ANCHOR_NEEDS_PLANE_MEANING
// Усиления 4 отсчётов ячейки 2×2 и уровень обрезки ОДНИМ обращением к карте виньетирования
// в центре ячейки (`lens_shading_axis_cell_centre_*`, решение 174).
struct TemporalCellGains {
    vec4 gains;
    float clip_level;
};

TemporalCellGains temporal_cell_gains_and_clip(uvec2 cell) {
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
    return TemporalCellGains(vec4(g00, g10, g01, g11), clip_level);
}
#endif

#endif
