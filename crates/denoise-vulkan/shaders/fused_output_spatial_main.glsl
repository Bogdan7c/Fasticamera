// Проход 3a слитого шумодава: чистый обратный перенос Anchored CR5 (группа 32×2, 0 Б SLM)
// в сетку текущего кадра -> {NormalizedMosaicPlane f32 | RGBA16F cell_out} + `frame_count_out`.
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;
layout(constant_id = 2) const uint TEMPORAL_SAMPLER = 2u;

#define FUSED_FRAME_BINDING 5
#define FUSED_NEEDS_PLANE_MEANING
#define PLANE_MEANING_BINDING 6
#define LENS_SHADING_MAP_BINDING 7
#ifdef FUSED_OUTPUT_CELL_IMAGE
#define FUSED_FORCE_CELL_CENTRE
#endif
#include "fused_common.glsl"
#ifdef SHADER_SUMMARY_BINDING
// Сводка (flight-recorder 04): близнец `*_summary.comp` считает, откуда взята выдача, по зонам кадра.
#include "fused_readout_summary.glsl"
#endif

#ifdef FUSED_OUTPUT_CELL_IMAGE
layout(set = 0, binding = 0, rgba16f) uniform writeonly image2D cell_out;
#else
layout(set = 0, binding = 0, std430) writeonly buffer PlaneOut {
    float samples[];
} plane_out;
#endif

layout(set = 0, binding = 1) uniform sampler2D memory_in_tex;
layout(set = 0, binding = 2) uniform utexture2D count_in_tex;
layout(set = 0, binding = 3) uniform texture2D current_dn_tex;
layout(set = 0, binding = 4) uniform utexture2D current_flags_tex;
layout(set = 0, binding = 8, r8ui) uniform writeonly uimage2D frame_count_out;

#ifdef SHADER_SUMMARY_BINDING
// Тело прохода вынесено из `main`, чтобы его раннее `return` не обходило `shader_summary_group_end()` с его `barrier()`:
// туда обязана дойти КАЖДАЯ нить группы. Обычный вариант собирается тем же `void main()`, что и до сводки.
void fused_output_body() {
#else
void main() {
#endif
    uint width = fused_frame.extent_and_flags.x;
    uint height = fused_frame.extent_and_flags.y;
    uint cw = width >> 1u;
    uint ch = height >> 1u;

    uvec2 cell = gl_GlobalInvocationID.xy;
    if (cell.x >= cw || cell.y >= ch) {
        return;
    }

    ivec2 cell_coord = ivec2(cell);
    ivec2 cell_extent = ivec2(int(cw), int(ch));
    FusedCellGains gc = fused_exact_cell_gains_and_clip(cell);

    vec4 out_dn;
    uint out_cbyte;
    if (fused_frame.extent_and_flags.z != 0u) {
        out_cbyte = texelFetch(count_in_tex, cell_coord, 0).r;
        out_dn = texelFetch(memory_in_tex, cell_coord, 0) * gc.gains;
#ifdef SHADER_SUMMARY_BINDING
        // Режим 1 — рестарт/откат; режим 2 — мягкая перевязка (выдаётся накопленная память этой сетки).
        rsum_class = (fused_frame.extent_and_flags.z == 1u) ? RSUM_RESTART_CELLS : RSUM_MEMORY_CELLS;
#endif
    } else {
        uint cur_mask = texelFetch(current_flags_tex, cell_coord, 0).r & 0xfu;
        vec4 cur_dn = texelFetch(current_dn_tex, cell_coord, 0) * gc.gains;
        vec2 anchor_uv;
        bool valid_proj = (cur_mask != 0xfu) && fused_anchor_project(
            fused_frame.frame_to_anchor_row0,
            fused_frame.frame_to_anchor_row1,
            fused_frame.frame_to_anchor_row2,
            cell_coord,
            cell_extent,
            anchor_uv);
        if (cur_mask == 0xfu) {
            out_cbyte = 0x81u;
            out_dn = cur_dn;
#ifdef SHADER_SUMMARY_BINDING
            rsum_class = RSUM_ALL_CLIPPED_CELLS;
#endif
        } else if (!valid_proj) {
            out_cbyte = 0x01u;
            out_dn = cur_dn;
#ifdef SHADER_SUMMARY_BINDING
            rsum_class = RSUM_NO_PROJECTION_CELLS;
#endif
        } else {
            ivec2 nearest_anchor = clamp(ivec2(floor(anchor_uv + vec2(0.5))), ivec2(0), cell_extent - ivec2(1));
            uint cbyte = texelFetch(count_in_tex, nearest_anchor, 0).r;
            if (fused_decode_count_frames(cbyte) <= 1.0 || fused_decode_count_saturated(cbyte)) {
                out_cbyte = 0x01u;
                out_dn = cur_dn;
#ifdef SHADER_SUMMARY_BINDING
                rsum_class = RSUM_FRESH_CELLS;
#endif
            } else {
                out_cbyte = cbyte;
                vec4 mem_dn = fused_anchor_sample(
                    memory_in_tex,
                    anchor_uv,
                    cell_extent,
                    fused_frame.inv_cell_and_exposure.xy,
                    TEMPORAL_SAMPLER);
                vec4 hist_dn = mem_dn * fused_frame.inv_cell_and_exposure.z * gc.gains;
                out_dn = (cur_mask == 0u)
                    ? hist_dn
                    : vec4(
                        ((cur_mask & 1u) != 0u) ? cur_dn.x : hist_dn.x,
                        ((cur_mask & 2u) != 0u) ? cur_dn.y : hist_dn.y,
                        ((cur_mask & 4u) != 0u) ? cur_dn.z : hist_dn.z,
                        ((cur_mask & 8u) != 0u) ? cur_dn.w : hist_dn.w);
#ifdef SHADER_SUMMARY_BINDING
                rsum_class = (cur_mask == 0u) ? RSUM_MEMORY_CELLS : RSUM_MIXED_CLIP_CELLS;
#endif
            }
        }
    }

#ifdef SHADER_SUMMARY_BINDING
    rsum_flush(out_cbyte);
#endif
    if (fused_frame.mode_flags.y != 0u) {
        imageStore(frame_count_out, cell_coord, uvec4(out_cbyte, 0u, 0u, 0u));
    }

#ifdef FUSED_OUTPUT_CELL_IMAGE
    imageStore(cell_out, cell_coord, out_dn);
#else
    uint x0 = cell.x * 2u;
    uint y0 = cell.y * 2u;
    uint row0 = y0 * width + x0;
    uint row1 = (y0 + 1u) * width + x0;
    vec4 out_norm = out_dn * FUSED_INV_DN_SCALE;
    plane_out.samples[row0] = out_norm.x;
    plane_out.samples[row0 + 1u] = out_norm.y;
    plane_out.samples[row1] = out_norm.z;
    plane_out.samples[row1 + 1u] = out_norm.w;
#endif
}

#ifdef SHADER_SUMMARY_BINDING
void main() {
    shader_summary_group_begin();
    fused_output_body();
    shader_summary_group_end();
}
#endif
