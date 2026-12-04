// Чтение пары отсчётов SampledR16 (`utexture2D` без сэмплера) для базовой пирамиды.
#include "pyramid_base_r16_bindings.glsl"

uvec2 read_raw_pair(uint rx, uint ry) {
    uint r0 = texelFetch(raw_frame, ivec2(int(rx), int(ry)), 0).r;
    uint r1 = texelFetch(raw_frame, ivec2(int(rx + 1u), int(ry)), 0).r;
    return uvec2(r0, r1);
}
