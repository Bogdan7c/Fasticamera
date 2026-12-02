// Источник RAW10 для продуктового переднего прохода видоискателя (общий для вариантов с AWB и без AWB).
// Включается ПОСЛЕ `viewfinder_front_awb_main.glsl` (использует `front.source_area.z` — шаг строки RAW10).

layout(set = 0, binding = 0, std430) readonly buffer PackedFrame {
    uint words[];
} packed_frame;

uvec2 front_read_raw_pair(uint x, uint y) {
    uint group_offset = y * front.source_area.z + (x >> 2u) * 5u;
    uint shift = (group_offset & 3u) * 8u;
    uint word_index = group_offset >> 2u;
    uint low_word = packed_frame.words[word_index];
    uint high_word = packed_frame.words[word_index + 1u];
    uint bytes_0_to_3 = shift == 0u ? low_word : ((low_word >> shift) | (high_word << (32u - shift)));
    uint byte_4 = (high_word >> shift) & 0xFFu;
    uint index_in_group = x & 3u;
    uint first = (((bytes_0_to_3 >> (8u * index_in_group)) & 0xFFu) << 2u) | ((byte_4 >> (2u * index_in_group)) & 3u);
    uint second_index = index_in_group + 1u;
    uint second = (((bytes_0_to_3 >> (8u * second_index)) & 0xFFu) << 2u) | ((byte_4 >> (2u * second_index)) & 3u);
    return uvec2(first, second);
}

uvec4 front_read_raw_cell(uvec2 frame_origin) {
    uvec2 upper = front_read_raw_pair(frame_origin.x, frame_origin.y);
    uvec2 lower = front_read_raw_pair(frame_origin.x, frame_origin.y + 1u);
    return uvec4(upper, lower);
}
