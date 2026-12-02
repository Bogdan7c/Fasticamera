// Общая выборка одиночной 3D-LUT (SingleCenter) цветового хвоста.
// Включающий файл ДО `#include` задаёт `COLOR_LUT_BINDING`, `FRAME_PARAMS_BINDING`, `TONE_BASE_PARAMS_BINDING`,
// а также подключает `quality_frame_params.glsl` и `quality_common.glsl`.

#include "v4_color_lut_common.glsl"

layout(constant_id = 3) const uint FIXED_TONE_MODEL = 0xFFFFFFFFu;
layout(set = 0, binding = COLOR_LUT_BINDING) uniform sampler3D color_lut;

uint lut_tone_model() {
    return FIXED_TONE_MODEL == 0xFFFFFFFFu ? tone_base_model() : FIXED_TONE_MODEL;
}

vec3 encoded_color_single_lut(vec3 camera_rgb) {
    vec3 entering = lut_entering_from_camera(camera_rgb, lut_tone_model());
    float grid_size = float(textureSize(color_lut, 0).x);
    vec3 uvw = log_shaper_lut_uvw(
        entering,
        geometry.pass_parameters.x,
        geometry.pass_parameters.y,
        geometry.pass_parameters.z,
        grid_size);
    return texture(color_lut, uvw).rgb;
}
