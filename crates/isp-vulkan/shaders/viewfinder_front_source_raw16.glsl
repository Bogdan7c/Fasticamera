// Источник RAW16 для продуктового переднего прохода видоискателя (общий для вариантов с AWB и без AWB).

layout(set = 0, binding = 0) uniform utexture2D raw_frame;

uvec4 front_read_raw_cell(uvec2 frame_origin) {
    uint r0 = texelFetch(raw_frame, ivec2(frame_origin.x, frame_origin.y), 0).r;
    uint r1 = texelFetch(raw_frame, ivec2(frame_origin.x + 1u, frame_origin.y), 0).r;
    uint r2 = texelFetch(raw_frame, ivec2(frame_origin.x, frame_origin.y + 1u), 0).r;
    uint r3 = texelFetch(raw_frame, ivec2(frame_origin.x + 1u, frame_origin.y + 1u), 0).r;
    return uvec4(r0, r1, r2, r3);
}
