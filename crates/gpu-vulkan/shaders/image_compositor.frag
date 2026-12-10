#version 450
// Компоновщик картинки на цель показа (сессия 07): берёт готовое изображение (выход ISP видоискателя,
// уже закодированное кривой экрана) и кладёт его в прямоугольник ЛОГИЧЕСКИХ (прямых) координат цели.
// Значения не меняются: линейная выборка «как есть», цель — UNORM (никогда не _SRGB), поэтому
// повторного кодирования нет. Вне прямоугольника — цвет фона (letterbox).
//
// Повороты дисплея: цель физическая, дисплей поворачивает её на display_turns четвертей по часовой
// (preTransform). Поэтому физические координаты пикселя переводятся в логические так же, как в
// raw_mosaic_main.glsl, но в непрерывной форме (центры пикселей — x + 0.5).

layout(set = 0, binding = 0) uniform sampler2D source_image;

layout(push_constant) uniform CompositeParameters {
    uint target_width;    // физическая ширина цели, пиксели
    uint target_height;   // физическая высота цели, пиксели
    uint display_turns;   // 0..3 четверти по часовой (SurfaceTransform)
    uint source_flags;    // биты 0..1: четверти поворота источника по часовой, бит 2: зеркало в прямом виде
    vec4 destination;     // x, y, ширина, высота прямоугольника в логических пикселях
    vec4 background;      // цвет вне прямоугольника
    vec4 window;          // окно источника (SourceWindow::mapping): origin.xy, step.xy — текселей
    vec4 content;         // x, y: размер содержимого источника, текселей (картинка может быть больше);
                          // z, w: базис поворота показа (cos θ / zoom, sin θ / zoom); 0, 0 — без поворота
    uvec4 view_params;    // x: код View Assist (0..6), y: маска ассистентов VA6, z: floatBits порога зебры, w: floatBits радиуса размытия (A2)
} parameters;

layout(location = 0) out vec4 out_color;

const uint TRANSFORM_PASSTHROUGH = 0u;
const uint TRANSFORM_ACESCCT_SRGB = 1u;
const uint TRANSFORM_ACESCCT_P3 = 2u;
const uint TRANSFORM_HLG_SRGB = 3u;
const uint TRANSFORM_HLG_P3 = 4u;
const uint TRANSFORM_PQ_SRGB = 5u;
const uint TRANSFORM_PQ_P3 = 6u;

const uint ASSISTANT_ZEBRA = 1u;

// Параметры нейтральной кино-кривой View Assist (`isp-model/src/view_assist.rs`, решение A1).
const float VIEW_ASSIST_TONE_CONTRAST = 1.25;
const float VIEW_ASSIST_TONE_SCALE_POW = 0.46897602;

// ACEScct (Academy S-2016-001).
const float ACESCCT_CUT_ENCODED = 0.15525114;
const float ACESCCT_SLOPE = 10.540238;
const float ACESCCT_INTERCEPT = 0.07290553;
const float ACESCCT_LOG_OFFSET = 9.72;
const float ACESCCT_LOG_SCALE = 17.52;

// HLG (ITU-R BT.2100 / BT.2408).
const float HLG_A = 0.17883277;
const float HLG_B = 1.0 - 4.0 * HLG_A;
const float HLG_C = 0.55991073;
const float HLG_SYSTEM_GAMMA = 1.2;
const float HDR_DIFFUSE_WHITE_NITS = 203.0;

// PQ (SMPTE ST 2084).
const float PQ_M1 = 2610.0 / 16384.0;
const float PQ_M2 = (2523.0 / 4096.0) * 128.0;
const float PQ_C1 = 3424.0 / 4096.0;
const float PQ_C2 = (2413.0 / 4096.0) * 32.0;
const float PQ_C3 = (2392.0 / 4096.0) * 32.0;
const float PQ_PEAK_NITS = 10000.0;

// sRGB OETF (IEC 61966-2-1).
const float SRGB_LINEAR_LIMIT = 0.0031308;
const float SRGB_LINEAR_SLOPE = 12.92;
const float SRGB_POWER_SCALE = 1.055;
const float SRGB_POWER_OFFSET = 0.055;
const float SRGB_INVERSE_EXPONENT = 1.0 / 2.4;

vec3 mul_rows(vec3 r0, vec3 r1, vec3 r2, vec3 v) {
    return vec3(
        (r0.x * v.x + r0.y * v.y) + r0.z * v.z,
        (r1.x * v.x + r1.y * v.y) + r1.z * v.z,
        (r2.x * v.x + r2.y * v.y) + r2.z * v.z
    );
}

vec3 ap1_to_srgb(vec3 ap1) {
    return mul_rows(
        vec3(1.70505095, -0.62179214, -0.08325887),
        vec3(-0.13025641, 1.14080477, -0.01054832),
        vec3(-0.02400336, -0.12896897, 1.15297234),
        ap1
    );
}

vec3 ap1_to_p3(vec3 ap1) {
    return mul_rows(
        vec3(1.37921417, -0.30886415, -0.07034998),
        vec3(-0.06933486, 1.08229673, -0.01296189),
        vec3(-0.00215901, -0.04545933, 1.04761839),
        ap1
    );
}

vec3 rec2020_to_srgb(vec3 r2020) {
    return mul_rows(
        vec3(1.66049099, -0.58764112, -0.07284986),
        vec3(-0.12455048, 1.13289988, -0.00834942),
        vec3(-0.01815076, -0.10057890, 1.11872971),
        r2020
    );
}

vec3 rec2020_to_p3(vec3 r2020) {
    return mul_rows(
        vec3(1.34357822, -0.28217968, -0.06139858),
        vec3(-0.06529745, 1.07578790, -0.01049046),
        vec3(0.00282179, -0.01959850, 1.01677668),
        r2020
    );
}

float srgb_encode_channel(float linear_val) {
    if (isnan(linear_val)) {
        return 0.0;
    }
    float c = clamp(linear_val, 0.0, 1.0);
    if (c <= SRGB_LINEAR_LIMIT) {
        return SRGB_LINEAR_SLOPE * c;
    }
    return SRGB_POWER_SCALE * pow(c, SRGB_INVERSE_EXPONENT) - SRGB_POWER_OFFSET;
}

vec3 encode_sdr_clamped(vec3 linear_rgb) {
    return vec3(
        srgb_encode_channel(linear_rgb.r),
        srgb_encode_channel(linear_rgb.g),
        srgb_encode_channel(linear_rgb.b)
    );
}

float acescct_decode_channel(float encoded) {
    if (isnan(encoded)) {
        return 0.0;
    }
    if (encoded <= ACESCCT_CUT_ENCODED) {
        return (encoded - ACESCCT_INTERCEPT) / ACESCCT_SLOPE;
    }
    return exp2(encoded * ACESCCT_LOG_SCALE - ACESCCT_LOG_OFFSET);
}

float view_assist_acescct_tone_channel(float linear_ap1) {
    if (isnan(linear_ap1) || linear_ap1 <= 0.0) {
        return 0.0;
    }
    float xp = pow(linear_ap1, VIEW_ASSIST_TONE_CONTRAST);
    return xp / (xp + VIEW_ASSIST_TONE_SCALE_POW);
}

float hdr_hlg_decode_channel(float signal) {
    if (isnan(signal) || signal <= 0.0) {
        return 0.0;
    }
    float v = min(signal, 1.0);
    float scene_e = (v <= 0.5)
        ? ((v * v) / 3.0)
        : ((exp((v - HLG_C) / HLG_A) + HLG_B) / 12.0);
    if (scene_e <= 0.0) {
        return 0.0;
    }
    return pow(scene_e, HLG_SYSTEM_GAMMA) * (1000.0 / HDR_DIFFUSE_WHITE_NITS);
}

float hdr_pq_decode_channel(float signal) {
    if (isnan(signal) || signal <= 0.0) {
        return 0.0;
    }
    float vp = pow(min(signal, 1.0), 1.0 / PQ_M2);
    float num = max(vp - PQ_C1, 0.0);
    float den = max(PQ_C2 - PQ_C3 * vp, 1e-7);
    float nits = PQ_PEAK_NITS * pow(num / den, 1.0 / PQ_M1);
    return nits / HDR_DIFFUSE_WHITE_NITS;
}

vec3 hdr_linear_to_sdr_rolloff(vec3 linear_rel_diffuse_white) {
    float max_c = max(max(linear_rel_diffuse_white.r, linear_rel_diffuse_white.g), linear_rel_diffuse_white.b);
    if (isnan(max_c) || max_c <= 0.0) {
        return vec3(0.0);
    }
    if (max_c <= 1.0) {
        return clamp(linear_rel_diffuse_white, 0.0, 1.0);
    }
    float knee = 0.85;
    float headroom = 1.0 - knee;
    float compressed_max = knee + headroom * ((max_c - knee) / ((max_c - knee) + headroom));
    float scale = compressed_max / max_c;
    return clamp(linear_rel_diffuse_white * scale, 0.0, 1.0);
}

vec3 apply_view_assist(vec3 encoded_rgb, uint transform_code) {
    if (transform_code == TRANSFORM_ACESCCT_SRGB || transform_code == TRANSFORM_ACESCCT_P3) {
        vec3 lin_ap1 = vec3(
            max(acescct_decode_channel(encoded_rgb.r), 0.0),
            max(acescct_decode_channel(encoded_rgb.g), 0.0),
            max(acescct_decode_channel(encoded_rgb.b), 0.0)
        );
        vec3 toned = vec3(
            view_assist_acescct_tone_channel(lin_ap1.r),
            view_assist_acescct_tone_channel(lin_ap1.g),
            view_assist_acescct_tone_channel(lin_ap1.b)
        );
        vec3 display_linear = (transform_code == TRANSFORM_ACESCCT_P3)
            ? ap1_to_p3(toned)
            : ap1_to_srgb(toned);
        return encode_sdr_clamped(display_linear);
    }
    if (transform_code == TRANSFORM_HLG_SRGB || transform_code == TRANSFORM_HLG_P3) {
        vec3 linear_2020 = vec3(
            hdr_hlg_decode_channel(encoded_rgb.r),
            hdr_hlg_decode_channel(encoded_rgb.g),
            hdr_hlg_decode_channel(encoded_rgb.b)
        );
        vec3 rolled = hdr_linear_to_sdr_rolloff(linear_2020);
        vec3 display_linear = (transform_code == TRANSFORM_HLG_P3)
            ? rec2020_to_p3(rolled)
            : rec2020_to_srgb(rolled);
        return encode_sdr_clamped(display_linear);
    }
    if (transform_code == TRANSFORM_PQ_SRGB || transform_code == TRANSFORM_PQ_P3) {
        vec3 linear_2020 = vec3(
            hdr_pq_decode_channel(encoded_rgb.r),
            hdr_pq_decode_channel(encoded_rgb.g),
            hdr_pq_decode_channel(encoded_rgb.b)
        );
        vec3 rolled = hdr_linear_to_sdr_rolloff(linear_2020);
        vec3 display_linear = (transform_code == TRANSFORM_PQ_P3)
            ? rec2020_to_p3(rolled)
            : rec2020_to_srgb(rolled);
        return encode_sdr_clamped(display_linear);
    }
    return encoded_rgb;
}

// Слоты экранных ассистентов VA6 поверх View Assist (не попадают в VideoOutputImage и кодер).
vec3 apply_assistant_overlays(vec3 display_rgb, vec3 source_rgb, uint assistant_mask, uint zebra_bits) {
    vec3 out_rgb = display_rgb;
    if ((assistant_mask & ASSISTANT_ZEBRA) != 0u) {
        float threshold = uintBitsToFloat(zebra_bits);
        float luma = dot(source_rgb, vec3(0.2126, 0.7152, 0.0722));
        if (luma >= threshold) {
            float stripe = mod(floor(gl_FragCoord.x + gl_FragCoord.y), 8.0);
            if (stripe < 4.0) {
                out_rgb = mix(out_rgb, vec3(0.95, 0.95, 0.95), 0.75);
            } else {
                out_rgb = mix(out_rgb, vec3(0.05, 0.05, 0.05), 0.75);
            }
        }
    }
    return out_rgb;
}

vec2 physical_to_logical(vec2 physical) {
    float width = float(parameters.target_width);
    float height = float(parameters.target_height);
    if (parameters.display_turns == 1u) {
        return vec2(height - physical.y, physical.x);
    } else if (parameters.display_turns == 2u) {
        return vec2(width - physical.x, height - physical.y);
    } else if (parameters.display_turns == 3u) {
        return vec2(physical.y, width - physical.x);
    }
    return physical;
}

void main() {
    vec2 logical = physical_to_logical(gl_FragCoord.xy);
    vec2 relative = (logical - parameters.destination.xy) / parameters.destination.zw;
    if (any(lessThan(relative, vec2(0.0))) || any(greaterThanEqual(relative, vec2(1.0)))) {
        out_color = parameters.background;
        return;
    }
    // Окно источника: поворот + зеркало источника (source_flags), затем содержимое в левом верхнем углу.
    // Выборка зажимается на полтекселя внутрь содержимого, чтобы билинейный фильтр не подмешал чужие текселя.
    vec2 src_rel = relative;
    // Поворот показа («окно в мир»): в ПИКСЕЛЯХ назначения вокруг центра прямоугольника, ДО зеркала и поворота источника
    // (угол — экранный, по часовой). Образ берётся обратным поворотом на −θ с вписывающим увеличением (уже в базисе):
    // src = (c·dx + s·dy, −s·dx + c·dy), (c, s) = (cos θ, sin θ) / zoom. Нули в content.zw — ветка пропускается, и
    // результат побитово прежний.
    if (parameters.content.z != 0.0 || parameters.content.w != 0.0) {
        vec2 centered = (logical - parameters.destination.xy) - 0.5 * parameters.destination.zw;
        vec2 rolled = vec2(
            parameters.content.z * centered.x + parameters.content.w * centered.y,
            -parameters.content.w * centered.x + parameters.content.z * centered.y
        );
        src_rel = rolled / parameters.destination.zw + 0.5;
    }
    if ((parameters.source_flags & 4u) != 0u) {
        src_rel.x = 1.0 - src_rel.x;
    }
    uint src_turns = parameters.source_flags & 3u;
    if (src_turns == 1u) {
        src_rel = vec2(src_rel.y, 1.0 - src_rel.x);
    } else if (src_turns == 2u) {
        src_rel = vec2(1.0 - src_rel.x, 1.0 - src_rel.y);
    } else if (src_turns == 3u) {
        src_rel = vec2(1.0 - src_rel.y, src_rel.x);
    }
    vec2 texel = parameters.window.xy + src_rel * parameters.window.zw;
    vec2 min_texel = vec2(0.5);
    vec2 max_texel = max(parameters.content.xy - 0.5, vec2(0.5));
    texel = clamp(texel, min_texel, max_texel);
    vec2 inv_src_size = 1.0 / vec2(textureSize(source_image, 0));
    vec4 sampled;
    if (parameters.view_params.w == 0u) {
        sampled = textureLod(source_image, texel * inv_src_size, 0.0);
    } else {
        float r = uintBitsToFloat(parameters.view_params.w);
        // 13-выборочный гауссов диск для мягкого размытия удержанного кадра перехода (A2).
        vec4 acc = textureLod(source_image, texel * inv_src_size, 0.0) * 0.16;
        vec2 inner[4] = vec2[4](
            vec2( 0.5,  0.0),
            vec2(-0.5,  0.0),
            vec2( 0.0,  0.5),
            vec2( 0.0, -0.5)
        );
        for (int i = 0; i < 4; ++i) {
            vec2 t = clamp(texel + inner[i] * r, min_texel, max_texel);
            acc += textureLod(source_image, t * inv_src_size, 0.0) * 0.11;
        }
        vec2 outer[8] = vec2[8](
            vec2( 1.0,  0.0),
            vec2(-1.0,  0.0),
            vec2( 0.0,  1.0),
            vec2( 0.0, -1.0),
            vec2( 0.70710678,  0.70710678),
            vec2(-0.70710678,  0.70710678),
            vec2( 0.70710678, -0.70710678),
            vec2(-0.70710678, -0.70710678)
        );
        for (int i = 0; i < 8; ++i) {
            vec2 t = clamp(texel + outer[i] * r, min_texel, max_texel);
            acc += textureLod(source_image, t * inv_src_size, 0.0) * 0.05;
        }
        sampled = acc;
    }
    if (parameters.view_params.x == TRANSFORM_PASSTHROUGH && parameters.view_params.y == 0u) {
        out_color = sampled;
        return;
    }
    vec3 viewed = apply_view_assist(sampled.rgb, parameters.view_params.x);
    if (parameters.view_params.y != 0u) {
        viewed = apply_assistant_overlays(viewed, sampled.rgb, parameters.view_params.y, parameters.view_params.z);
    }
    out_color = vec4(viewed, sampled.a);
}
