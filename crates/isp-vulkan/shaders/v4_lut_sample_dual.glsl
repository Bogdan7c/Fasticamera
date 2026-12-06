// Общая выборка двойной 3D-LUT (DualCenterCorner) со своим белым точки виньетирования `L(x, y)`.
// Включающий файл ДО `#include` задаёт `LENS_SHADING_MAP_BINDING`, `COLOR_LUT_LOW_BINDING`,
// `COLOR_LUT_HIGH_BINDING`, `FRAME_PARAMS_BINDING`, `TONE_BASE_PARAMS_BINDING` и подключает
// `quality_frame_params.glsl`, `quality_common.glsl`.

#include "lens_shading.glsl"
#include "v4_color_lut_common.glsl"

layout(constant_id = 3) const uint FIXED_TONE_MODEL = 0xFFFFFFFFu;
layout(set = 0, binding = COLOR_LUT_LOW_BINDING) uniform sampler3D color_lut_low;
layout(set = 0, binding = COLOR_LUT_HIGH_BINDING) uniform sampler3D color_lut_high;

uint lut_tone_model() {
    return FIXED_TONE_MODEL == 0xFFFFFFFFu ? tone_base_model() : FIXED_TONE_MODEL;
}

float lut_pixel_white_level(uvec2 valid_pixel) {
    vec4 map_gains = vec4(1.0);
    if (lens_shading_enabled()) {
        map_gains = lens_shading_gains(lens_shading_axis_x(valid_pixel.x), lens_shading_axis_y(valid_pixel.y));
    }
    return lens_shading_white_level(map_gains, tone_base_white_balance());
}

vec3 encoded_color_dual_lut(vec3 camera_rgb, uvec2 valid_pixel) {
    vec3 entering = lut_entering_from_camera(camera_rgb, lut_tone_model());
    float offset = geometry.pass_parameters.x;
    float log_min = log2(offset);
    float inv_log_span = geometry.pass_parameters.y;
    float grid_size = float(textureSize(color_lut_low, 0).x);
    vec3 uvw = log_shaper_lut_uvw(entering, offset, log_min, inv_log_span, grid_size);
    vec3 low_out = texture(color_lut_low, uvw).rgb;
    if (geometry.pass_parameters.w <= 0.0) {
        return low_out;
    }
    vec3 high_out = texture(color_lut_high, uvw).rgb;

    float white_level = max(lut_pixel_white_level(valid_pixel), 1.0);
    float alpha = clamp(
        (log2(white_level) - geometry.pass_parameters.z) * geometry.pass_parameters.w,
        0.0,
        1.0);
    return mix(low_out, high_out, alpha);
}
