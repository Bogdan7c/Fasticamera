// Начало памяти временного слоя (решение учёта FrameDecision::Restart). Двойник CPU — denoise_model::driver::restart:
// выход = вход бит-в-бит, память = вход / g (опорная экспозиция — этот кадр, r = 1), число кадров = 1, метка насыщения
// — у обрезанных или насыщенных отсчётов.
//
// Выход по режиму шва (specialization constant 3, пайплайн на режим, оба создаются заранее):
//   0 — «на месте» (MosaicStageAccess::InPlace): плоскость кадра и есть выход, она уже равна входу — не пишется;
//   1 — «чтение соседей» (ReadNeighbours): выход — другой буфер со старым кадром, вход копируется в него целиком
//       (контракт шва: такая стадия пишет каждый пиксель выхода).
// Одна нить — одна ячейка 2×2. Включающий .comp задаёт точность памяти (TEMPORAL_MEMORY_F16 или нет).
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;

#define PLANE_IN_BINDING 0
#define TEMPORAL_MEMORY_OUT_BINDING 1
#define TEMPORAL_COUNT_OUT_BINDING 2
#define TEMPORAL_FRAME_BINDING 3
#define PLANE_MEANING_BINDING 4
#define LENS_SHADING_MAP_BINDING 5
#define PLANE_OUT_BINDING 6

layout(constant_id = 3) const uint TEMPORAL_RESTART_WRITES_OUTPUT = 0u;

layout(set = 0, binding = PLANE_IN_BINDING, std430) readonly buffer PlaneIn { float values[]; } plane_in;
layout(set = 0, binding = PLANE_OUT_BINDING, std430) writeonly buffer PlaneOut { float values[]; } plane_out;

#include "mosaic_plane_meaning.glsl"
#include "temporal_frame.glsl"
#include "temporal_memory.glsl"
#include "temporal_gain.glsl"

// Значение памяти и число кадров со знаком метки для отсчёта xy.
vec2 restart_sample(uvec2 xy) {
    float current = plane_in.values[temporal_index(xy)];
    TemporalGainAndClip gain_and_clip = temporal_gain_and_clip(xy);
    float gain = gain_and_clip.gain;
    bool saturated = temporal_current_untrusted(current, gain, gain_and_clip.clip_level);
    return vec2(current / gain, temporal_signed_count(1.0, saturated));
}

void main() {
    uvec2 cell = gl_GlobalInvocationID.xy;
    if (cell.x * 2u >= temporal_width() || cell.y * 2u >= temporal_height()) {
        return;
    }
    uvec2 origin = cell * 2u;
    for (uint row = 0u; row < 2u; ++row) {
        uvec2 left = origin + uvec2(0u, row);
        if (TEMPORAL_RESTART_WRITES_OUTPUT != 0u) {
            // Копия бит-в-бит: значение не проходит через арифметику.
            plane_out.values[temporal_index(left)] = plane_in.values[temporal_index(left)];
            plane_out.values[temporal_index(left) + 1u] = plane_in.values[temporal_index(left) + 1u];
        }
        vec2 first = restart_sample(left);
        vec2 second = restart_sample(left + uvec2(1u, 0u));
        temporal_memory_store_pair(left, vec2(first.x, second.x), vec2(first.y, second.y));
    }
}
