// Слитый видео-ISP со стабилизационным варпом `WarpGrid`:
// «CleanedCellImage (RGBA16F) → 4-фазный TMU-варп по блокам 2×2 + двойная 3D-LUT» в `A2B10G10R10_UNORM`.
//
// Одна нить обрабатывает 2×2 выходных пикселя `(cx, cy)`, разделяя чтение 4 узлов WarpGrid
// и расчёт собственного белого `alpha` между всеми 4 пикселями (как `video_fused_ha_dual_lut`).

#define FRAME_PARAMS_BINDING 1
#define TONE_BASE_PARAMS_BINDING 3
#define LENS_SHADING_MAP_BINDING 4
#define COLOR_LUT_LOW_BINDING 5
#define COLOR_LUT_HIGH_BINDING 6
#define WARP_GRID_BINDING 7
#include "quality_frame_params.glsl"
#include "quality_common.glsl"

layout(set = 0, binding = 0) uniform sampler2D cleaned_cells;
#include "video_fused_output.glsl"

#include "video_fused_warp_sample.glsl"
#include "v4_lut_sample_dual.glsl"

float video_warp_white_level(uvec2 valid_pixel) {
    vec4 map_gains = vec4(1.0);
    if (lens_shading_enabled()) {
        map_gains = lens_shading_gains(
            lens_shading_axis_x(valid_pixel.x),
            lens_shading_axis_y(valid_pixel.y));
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

    uint tone_model = lut_tone_model();
    float offset = geometry.pass_parameters.x;
    float log_min = log2(offset);
    float inv_log_span = geometry.pass_parameters.y;
    float grid_size = float(textureSize(color_lut_low, 0).x);
    bool use_dual = geometry.pass_parameters.w > 0.0;

    float alpha = 0.0;
    if (use_dual) {
        float white_level = video_warp_white_level(valid_center);
        alpha = clamp((log2(white_level) - geometry.pass_parameters.z) * geometry.pass_parameters.w, 0.0, 1.0);
    }

    int ox = int(cx * 2u);
    int oy = int(cy * 2u);
    video_store_pixel(ivec2(ox,     oy), video_encode_lut_pixel(rgb00, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual));
    video_store_pixel(ivec2(ox + 1, oy), video_encode_lut_pixel(rgb10, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual));
    video_store_pixel(ivec2(ox,     oy + 1), video_encode_lut_pixel(rgb01, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual));
    video_store_pixel(ivec2(ox + 1, oy + 1), video_encode_lut_pixel(rgb11, tone_model, offset, log_min, inv_log_span, grid_size, alpha, use_dual));
}
