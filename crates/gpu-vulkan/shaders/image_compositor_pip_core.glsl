// Общее тело двухслойного компоновщика PiP: однопроходный вариант (`image_compositor_pip.frag`) и вариант «карточка
// поверх готового кадра» (`image_compositor_pip_card_over.frag`, `#define PIP_CARD_OVER`).
// Двухслойный GPU-компоновщик для режима Dual-Cam PiP (`VD17`):
// за один фрагментный проход склеивает основной слой и плавающее скруглённое окошко PiP
// (с тонкой светлой рамкой, мягкой тенью, независимым поворотом/зеркалом, размытием A2
// при холодной смене объективов и экранным `View Assist` / `VA6` без второго прохода ISP).

layout(set = 0, binding = 0) uniform sampler2D base_image;
layout(set = 0, binding = 1) uniform sampler2D pip_image;

layout(set = 0, binding = 2, std140) uniform PipCompositeUniform {
    uvec4 target_info;     // x: target_width, y: target_height, z: display_turns, w: base_source_flags
    uvec4 pip_info;        // x: pip_source_flags, y: view_transform, z: assistant_mask, w: zebra_bits
    vec4 base_destination; // x, y, width, height основного кадра в логических пикселях
    vec4 base_window;      // origin.xy, step.xy (тексели)
    vec4 base_content;     // x: content_w, y: content_h, z: base_blur_radius_px, w: pip_blur_radius_px
    vec4 pip_destination;  // x, y, width, height окошка PiP в логических пикселях
    vec4 pip_window;       // origin.xy, step.xy (тексели)
    vec4 pip_content;      // x: content_w, y: content_h, z: corner_radius_px, w: border_width_px
    vec4 background;       // цвет фона вне base_destination
    vec4 border_color;     // цвет и прозрачность рамки PiP
    vec4 shadow_params;    // x: offset_x_px, y: offset_y_px, z: spread_px, w: shadow_alpha
} u;

layout(location = 0) out vec4 out_color;

const uint TRANSFORM_PASSTHROUGH = 0u;
const uint TRANSFORM_ACESCCT_SRGB = 1u;
const uint TRANSFORM_ACESCCT_P3 = 2u;
const uint TRANSFORM_HLG_SRGB = 3u;
const uint TRANSFORM_HLG_P3 = 4u;
const uint TRANSFORM_PQ_SRGB = 5u;
const uint TRANSFORM_PQ_P3 = 6u;

const uint ASSISTANT_ZEBRA = 1u;

const float VIEW_ASSIST_TONE_CONTRAST = 1.25;
const float VIEW_ASSIST_TONE_SCALE_POW = 0.46897602;

const float ACESCCT_CUT_ENCODED = 0.15525114;
const float ACESCCT_SLOPE = 10.540238;
const float ACESCCT_INTERCEPT = 0.07290553;
const float ACESCCT_LOG_OFFSET = 9.72;
const float ACESCCT_LOG_SCALE = 17.52;

const float HLG_A = 0.17883277;
const float HLG_B = 1.0 - 4.0 * HLG_A;
const float HLG_C = 0.55991073;
const float HLG_SYSTEM_GAMMA = 1.2;
const float HDR_DIFFUSE_WHITE_NITS = 203.0;

const float PQ_M1 = 2610.0 / 16384.0;
const float PQ_M2 = (2523.0 / 4096.0) * 128.0;
const float PQ_C1 = 3424.0 / 4096.0;
const float PQ_C2 = (2413.0 / 4096.0) * 32.0;
const float PQ_C3 = (2392.0 / 4096.0) * 32.0;
const float PQ_PEAK_NITS = 10000.0;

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
    float width = float(u.target_info.x);
    float height = float(u.target_info.y);
    uint display_turns = u.target_info.z;
    if (display_turns == 1u) {
        return vec2(height - physical.y, physical.x);
    } else if (display_turns == 2u) {
        return vec2(width - physical.x, height - physical.y);
    } else if (display_turns == 3u) {
        return vec2(physical.y, width - physical.x);
    }
    return physical;
}

vec2 apply_source_flags(vec2 relative, uint source_flags) {
    vec2 src_rel = relative;
    if ((source_flags & 4u) != 0u) {
        src_rel.x = 1.0 - src_rel.x;
    }
    uint src_turns = source_flags & 3u;
    if (src_turns == 1u) {
        src_rel = vec2(src_rel.y, 1.0 - src_rel.x);
    } else if (src_turns == 2u) {
        src_rel = vec2(1.0 - src_rel.x, 1.0 - src_rel.y);
    } else if (src_turns == 3u) {
        src_rel = vec2(1.0 - src_rel.y, src_rel.x);
    }
    return src_rel;
}

vec4 sample_layer(sampler2D tex, vec2 rel, uint source_flags, vec4 window, vec2 content_size, float blur_radius) {
    vec2 src_rel = apply_source_flags(clamp(rel, vec2(0.0), vec2(1.0)), source_flags);
    vec2 texel = window.xy + src_rel * window.zw;
    vec2 min_texel = vec2(0.5);
    vec2 max_texel = max(content_size - 0.5, vec2(0.5));
    texel = clamp(texel, min_texel, max_texel);
    vec2 inv_src_size = 1.0 / vec2(textureSize(tex, 0));
    if (blur_radius <= 0.0) {
        return textureLod(tex, texel * inv_src_size, 0.0);
    }
    vec4 acc = textureLod(tex, texel * inv_src_size, 0.0) * 0.16;
    vec2 inner[4] = vec2[4](
        vec2( 0.5,  0.0),
        vec2(-0.5,  0.0),
        vec2( 0.0,  0.5),
        vec2( 0.0, -0.5)
    );
    for (int i = 0; i < 4; ++i) {
        vec2 t = clamp(texel + inner[i] * blur_radius, min_texel, max_texel);
        acc += textureLod(tex, t * inv_src_size, 0.0) * 0.11;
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
        vec2 t = clamp(texel + outer[i] * blur_radius, min_texel, max_texel);
        acc += textureLod(tex, t * inv_src_size, 0.0) * 0.05;
    }
    return acc;
}

float sd_rounded_box(vec2 p, vec2 half_size, float radius) {
    vec2 q = abs(p) - half_size + vec2(radius);
    return min(max(q.x, q.y), 0.0) + length(max(q, 0.0)) - radius;
}

#ifdef PIP_CARD_OVER
// Вариант «карточка поверх готового кадра»: рисует ТОЛЬКО карточку (скругление, рамка, тень) и ничего не читает из
// основного слоя. Выход — предумноженный цвет: `rgb = цвет карточки · покрытие`, `a = 1 − (1 − тень)(1 − покрытие)`;
// смешивание цели `ONE, ONE_MINUS_SRC_ALPHA` даёт ровно тот же результат, что однопроходный вариант:
//   base·(1 − тень)·(1 − покрытие) + карточка·покрытие.
// Вне прямоугольника карточки с тенью пиксель не трогается (`discard`: основной кадр там уже записан в цель).
void main() {
    vec2 logical = physical_to_logical(gl_FragCoord.xy);
    vec2 pip_half = 0.5 * u.pip_destination.zw;
    vec2 pip_center = u.pip_destination.xy + pip_half;
    vec2 p_card = logical - pip_center;
    float shadow_margin = (u.shadow_params.w > 0.0)
        ? (max(u.shadow_params.z, 1.0) + max(abs(u.shadow_params.x), abs(u.shadow_params.y)) + 1.5)
        : 1.5;
    if (abs(p_card.x) > pip_half.x + shadow_margin || abs(p_card.y) > pip_half.y + shadow_margin) {
        discard;
    }
    float radius = clamp(u.pip_content.z, 0.0, min(pip_half.x, pip_half.y));
    float d_card = sd_rounded_box(p_card, pip_half, radius);
    vec2 pip_rel = (logical - u.pip_destination.xy) / u.pip_destination.zw;
    if (d_card <= -0.75) {
        // Непрозрачная внутренность: карточка заменяет пиксель целиком.
        vec3 card_rgb = sample_layer(pip_image, pip_rel, u.pip_info.x, u.pip_window, u.pip_content.xy, u.base_content.w).rgb;
        float border_w = max(u.pip_content.w, 0.0);
        if (border_w > 0.0 && u.border_color.a > 0.0 && d_card > -border_w - 0.75) {
            float border_band = smoothstep(-border_w - 0.75, -border_w + 0.25, d_card);
            card_rgb = mix(card_rgb, u.border_color.rgb, u.border_color.a * border_band);
        }
        out_color = vec4(card_rgb, 1.0);
        return;
    }
    float shadow = 0.0;
    if (u.shadow_params.w > 0.0) {
        float d_shadow = sd_rounded_box(p_card - u.shadow_params.xy, pip_half, radius);
        float spread = max(u.shadow_params.z, 1.0);
        shadow = clamp(u.shadow_params.w * (1.0 - smoothstep(0.0, spread, max(d_shadow, 0.0))), 0.0, 1.0);
    }
    vec3 card_rgb = vec3(0.0);
    float card_alpha = 0.0;
    if (d_card < 1.0) {
        card_rgb = sample_layer(pip_image, pip_rel, u.pip_info.x, u.pip_window, u.pip_content.xy, u.base_content.w).rgb;
        float border_w = max(u.pip_content.w, 0.0);
        if (border_w > 0.0 && u.border_color.a > 0.0) {
            float border_band = smoothstep(-border_w - 0.75, -border_w + 0.25, d_card);
            card_rgb = mix(card_rgb, u.border_color.rgb, u.border_color.a * border_band);
        }
        card_alpha = 1.0 - smoothstep(-0.75, 0.75, d_card);
    }
    out_color = vec4(card_rgb * card_alpha, 1.0 - (1.0 - shadow) * (1.0 - card_alpha));
}
#else
void main() {
    vec2 logical = physical_to_logical(gl_FragCoord.xy);
    vec2 base_rel = (logical - u.base_destination.xy) / u.base_destination.zw;
    if (any(lessThan(base_rel, vec2(0.0))) || any(greaterThanEqual(base_rel, vec2(1.0)))) {
        out_color = u.background;
        return;
    }

    vec2 pip_half = 0.5 * u.pip_destination.zw;
    vec2 pip_center = u.pip_destination.xy + pip_half;
    vec2 p_card = logical - pip_center;
    float shadow_margin = (u.shadow_params.w > 0.0)
        ? (max(u.shadow_params.z, 1.0) + max(abs(u.shadow_params.x), abs(u.shadow_params.y)) + 1.5)
        : 1.5;

    vec3 composited_rgb;
    float out_alpha;

    // Быстрый путь вне AABB карточки PiP и её тени (~85 % пикселей 4K-кадра):
    // пропускаем обе SDF-функции `sd_rounded_box`, расчёт тени и выборку `pip_image`.
    if (abs(p_card.x) > pip_half.x + shadow_margin || abs(p_card.y) > pip_half.y + shadow_margin) {
        vec4 base_sample = sample_layer(
            base_image,
            base_rel,
            u.target_info.w,
            u.base_window,
            u.base_content.xy,
            u.base_content.z
        );
        composited_rgb = base_sample.rgb;
        out_alpha = base_sample.a;
    } else {
        float radius = clamp(u.pip_content.z, 0.0, min(pip_half.x, pip_half.y));
        float d_card = sd_rounded_box(p_card, pip_half, radius);

        if (d_card <= -0.75) {
            // Непрозрачная внутренность карточки PiP: `base_image` полностью перекрыт и не читается.
            vec2 pip_rel = (logical - u.pip_destination.xy) / u.pip_destination.zw;
            vec4 pip_sample = sample_layer(
                pip_image,
                pip_rel,
                u.pip_info.x,
                u.pip_window,
                u.pip_content.xy,
                u.base_content.w
            );
            composited_rgb = pip_sample.rgb;
            float border_w = max(u.pip_content.w, 0.0);
            if (border_w > 0.0 && u.border_color.a > 0.0 && d_card > -border_w - 0.75) {
                float border_band = smoothstep(-border_w - 0.75, -border_w + 0.25, d_card);
                composited_rgb = mix(composited_rgb, u.border_color.rgb, u.border_color.a * border_band);
            }
            out_alpha = pip_sample.a;
        } else {
            vec4 base_sample = sample_layer(
                base_image,
                base_rel,
                u.target_info.w,
                u.base_window,
                u.base_content.xy,
                u.base_content.z
            );
            composited_rgb = base_sample.rgb;
            out_alpha = base_sample.a;

            // Мягкая тень под карточкой PiP (за пределами карточки).
            if (u.shadow_params.w > 0.0) {
                float d_shadow = sd_rounded_box(p_card - u.shadow_params.xy, pip_half, radius);
                float spread = max(u.shadow_params.z, 1.0);
                float shadow = u.shadow_params.w * (1.0 - smoothstep(0.0, spread, max(d_shadow, 0.0)));
                composited_rgb *= (1.0 - clamp(shadow, 0.0, 1.0));
            }

            // Переходная кромка окошка PiP + внутренняя рамка.
            if (d_card < 1.0) {
                vec2 pip_rel = (logical - u.pip_destination.xy) / u.pip_destination.zw;
                vec4 pip_sample = sample_layer(
                    pip_image,
                    pip_rel,
                    u.pip_info.x,
                    u.pip_window,
                    u.pip_content.xy,
                    u.base_content.w
                );
                vec3 card_rgb = pip_sample.rgb;
                float border_w = max(u.pip_content.w, 0.0);
                if (border_w > 0.0 && u.border_color.a > 0.0) {
                    float border_band = smoothstep(-border_w - 0.75, -border_w + 0.25, d_card);
                    card_rgb = mix(card_rgb, u.border_color.rgb, u.border_color.a * border_band);
                }
                float card_alpha = 1.0 - smoothstep(-0.75, 0.75, d_card);
                composited_rgb = mix(composited_rgb, card_rgb, card_alpha);
            }
        }
    }

    uint view_transform = u.pip_info.y;
    uint assistant_mask = u.pip_info.z;
    if (view_transform == TRANSFORM_PASSTHROUGH && assistant_mask == 0u) {
        out_color = vec4(composited_rgb, out_alpha);
        return;
    }
    vec3 viewed = apply_view_assist(composited_rgb, view_transform);
    if (assistant_mask != 0u) {
        viewed = apply_assistant_overlays(viewed, composited_rgb, assistant_mask, u.pip_info.w);
    }
    out_color = vec4(viewed, out_alpha);
}
#endif
