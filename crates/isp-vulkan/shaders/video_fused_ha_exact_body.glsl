// Эталонный проход видео-ISP `16b`: «CleanedCellImage (RGBA16F) → Hamilton–Adams 5×5 + точный цветовой хвост»
// в `A2B10G10R10_UNORM` для паритетных проверок `video_lut_parity` на `BenchScene::Probe`.

#define FRAME_PARAMS_BINDING 1
#define TONE_BASE_PARAMS_BINDING 3
#define LENS_SHADING_MAP_BINDING 4
#define LOOK_PARAMS_BINDING 5
#define LOOK_LUT_BINDING 6
#include "quality_frame_params.glsl"
#include "quality_common.glsl"
#include "v4_output_color.glsl"

layout(set = 0, binding = 0) uniform texture2D cleaned_cells;
#include "video_fused_output.glsl"

#include "video_fused_cell_ha.glsl"

void main() {
    uint cx = gl_GlobalInvocationID.x;
    uint cy = gl_GlobalInvocationID.y;
    uint out_cells_w = geometry.width >> 1u;
    uint out_cells_h = geometry.height >> 1u;
    if (cx >= out_cells_w || cy >= out_cells_h) {
        return;
    }

    uint crop_cx = geometry.pass_mode & 0xFFFFu;
    uint crop_cy = geometry.pass_mode >> 16u;
    uint clean_cw = frame.output_origin.z;
    uint clean_ch = frame.output_origin.w;

    vec3 rgb00;
    vec3 rgb10;
    vec3 rgb01;
    vec3 rgb11;
    video_demosaic_ha_cell(cx + crop_cx, cy + crop_cy, clean_cw, clean_ch, rgb00, rgb10, rgb01, rgb11);

    uvec2 valid_cell = frame.output_origin.xy + uvec2(cx * 2u, cy * 2u);
    int ox = int(cx * 2u);
    int oy = int(cy * 2u);
    video_store_pixel(ivec2(ox,     oy), encoded_color(rgb00, valid_cell));
    video_store_pixel(ivec2(ox + 1, oy), encoded_color(rgb10, valid_cell + uvec2(1u, 0u)));
    video_store_pixel(ivec2(ox,     oy + 1), encoded_color(rgb01, valid_cell + uvec2(0u, 1u)));
    video_store_pixel(ivec2(ox + 1, oy + 1), encoded_color(rgb11, valid_cell + uvec2(1u, 1u)));
}
