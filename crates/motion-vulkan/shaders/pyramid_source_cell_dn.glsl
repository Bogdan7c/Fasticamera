// Чтение уже упакованных ячеек `current_dn` / `values_dn` (`RGBA16F`, `0..1024 DN`) для базовой пирамиды.
layout(set = 0, binding = 0) uniform texture2D cell_dn_tex;

#include "pyramid_base_common_bindings.glsl"

#define CELL_DN_L0_DIRECT
float compute_l0_cell(uint gx0, uint gy0) {
    vec4 cell = texelFetch(cell_dn_tex, ivec2(int(gx0), int(gy0)), 0);
    // Ячейки уже в DN с вычтенным уровнем чёрного (RGBA = 4 фазы 2×2).
    return dot(cell, vec4(1.0));
}
