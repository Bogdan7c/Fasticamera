// Эталонный проход видео-ISP со стабилизационным варпом `WarpGrid`:
// «CleanedCellImage (RGBA16F) → 4-фазный TMU-варп 2×2 + точный цветовой хвост» в `A2B10G10R10_UNORM`.

#define FRAME_PARAMS_BINDING 1
#define TONE_BASE_PARAMS_BINDING 3
#define LENS_SHADING_MAP_BINDING 4
#define LOOK_PARAMS_BINDING 5
#define LOOK_LUT_BINDING 6
#define WARP_GRID_BINDING 7
#include "quality_frame_params.glsl"
#include "quality_common.glsl"
#include "v4_output_color.glsl"

layout(set = 0, binding = 0) uniform sampler2D cleaned_cells;
#include "video_fused_output.glsl"

#include "video_fused_warp_sample.glsl"

void main() {
    uint cx = gl_GlobalInvocationID.x;
    uint cy = gl_GlobalInvocationID.y;
    uint out_cells_w = geometry.width >> 1u;
    uint out_cells_h = geometry.height >> 1u;
    if (cx >= out_cells_w || cy >= out_cells_h) {
        return;
    }

    vec2 m00, m10, m01, m11, m_center;
    video_warp_block2x2_positions(cx, cy, geometry.width, geometry.height, m00, m10, m01, m11, m_center);

    vec2 max_m = vec2(float(warp_grid.grid_info.z * 2u - 1u), float(warp_grid.grid_info.w * 2u - 1u));
    vec2 max_c = vec2(float(warp_grid.grid_info.z - 1u), float(warp_grid.grid_info.w - 1u));
    vec2 inv_cap = 1.0 / vec2(textureSize(cleaned_cells, 0));
    uint cfa_code = geometry.cfa_code;

    vec3 rgb00 = video_warp_sample_mosaic_pos(m00, inv_cap, max_m, max_c, cfa_code);
    vec3 rgb10 = video_warp_sample_mosaic_pos(m10, inv_cap, max_m, max_c, cfa_code);
    vec3 rgb01 = video_warp_sample_mosaic_pos(m01, inv_cap, max_m, max_c, cfa_code);
    vec3 rgb11 = video_warp_sample_mosaic_pos(m11, inv_cap, max_m, max_c, cfa_code);

    uvec2 vp00 = video_warp_valid_pixel(clamp(m00, vec2(0.0), max_m));
    uvec2 vp10 = video_warp_valid_pixel(clamp(m10, vec2(0.0), max_m));
    uvec2 vp01 = video_warp_valid_pixel(clamp(m01, vec2(0.0), max_m));
    uvec2 vp11 = video_warp_valid_pixel(clamp(m11, vec2(0.0), max_m));

    int ox = int(cx * 2u);
    int oy = int(cy * 2u);
    video_store_pixel(ivec2(ox,     oy), encoded_color(rgb00, vp00));
    video_store_pixel(ivec2(ox + 1, oy), encoded_color(rgb10, vp10));
    video_store_pixel(ivec2(ox,     oy + 1), encoded_color(rgb01, vp01));
    video_store_pixel(ivec2(ox + 1, oy + 1), encoded_color(rgb11, vp11));
}
