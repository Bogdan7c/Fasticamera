// Чтение пары отсчётов u16 из storage-буфера для базовой пирамиды.
#include "pyramid_base_bindings.glsl"

uint raw_u16_at(uint sample_index) {
    uint word = raw_in.words[sample_index >> 1u];
    return (word >> ((sample_index & 1u) * 16u)) & 0xFFFFu;
}

uvec2 read_raw_pair(uint rx, uint ry) {
    uint base = ry * params.dims.z + rx;
    return uvec2(raw_u16_at(base), raw_u16_at(base + 1u));
}
