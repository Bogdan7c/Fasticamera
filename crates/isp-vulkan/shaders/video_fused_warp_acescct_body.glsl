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
    video_store_pixel(ivec2(ox,     oy), encode_acescct_pixel(rgb00, exposure_scale));
    video_store_pixel(ivec2(ox + 1, oy), encode_acescct_pixel(rgb10, exposure_scale));
    video_store_pixel(ivec2(ox,     oy + 1), encode_acescct_pixel(rgb01, exposure_scale));
    video_store_pixel(ivec2(ox + 1, oy + 1), encode_acescct_pixel(rgb11, exposure_scale));
}
