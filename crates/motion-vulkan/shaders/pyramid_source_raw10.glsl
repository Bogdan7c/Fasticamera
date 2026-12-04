// Чтение пары отсчётов RAW10 (4 пикселя в 5 байтах) для базовой пирамиды.
#include "pyramid_base_bindings.glsl"

uint raw_byte_at(uint byte_offset) {
    return (raw_in.words[byte_offset >> 2u] >> ((byte_offset & 3u) * 8u)) & 0xFFu;
}

uvec2 read_raw_pair(uint rx, uint ry) {
    uint group_offset = ry * params.dims.z + (rx >> 2u) * 5u;
    uint idx0 = rx & 3u;
    uint low_byte = raw_byte_at(group_offset + 4u);
    uint r0 = (raw_byte_at(group_offset + idx0) << 2u) | ((low_byte >> (2u * idx0)) & 3u);
    uint r1 = (raw_byte_at(group_offset + idx0 + 1u) << 2u) | ((low_byte >> (2u * (idx0 + 1u))) & 3u);
    return uvec2(r0, r1);
}
