// Привязки для буферного входа (RAW10 / u16).

layout(set = 0, binding = 0, std430) readonly buffer RawInput {
    uint words[];
} raw_in;

#include "pyramid_base_common_bindings.glsl"
