// Привязки и параметры прохода построения базовой пирамиды яркости.

layout(set = 0, binding = 0, std430) readonly buffer RawInput {
    uint words[];
} raw_in;

layout(set = 0, binding = 1, std430) writeonly buffer PyramidOut {
    float pixels[];
} pyr;

layout(set = 0, binding = 2, std140) uniform PyramidParams {
    // (src_width, src_height, src_row_stride, l0_offset)
    uvec4 dims;
    // (l0_w, l0_h, l1_w, l1_h)
    uvec4 level_dims;
    // (l1_offset, grid_cols, grid_rows, src_offset_x)
    uvec4 offsets;
    // (src_offset_y, 0, 0, 0)
    uvec4 extras;
    // (black_sum, 0, 0, 0)
    vec4 black_sum_and_pad;
} params;

layout(set = 0, binding = 3, std430) buffer NoiseHist {
    uint bins[];
} hist;
