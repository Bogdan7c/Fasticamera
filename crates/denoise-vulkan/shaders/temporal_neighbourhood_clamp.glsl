// Кандидат 2 временного слоя: накопление с зажимом памяти к окрестности текущего кадра. Строка в строку повторяет
// правило CPU denoise_model::candidates::neighbourhood_clamp (там — объяснение каждого шага и зачем) и запись рамки
// denoise_model::driver (память = выход / (g·r), метка насыщения). Одна нить — одна ячейка 2×2 плоскости (так нить
// пишет целые слова пар f16 памяти, гонок по словам нет), правило — по каждому отсчёту ячейки.
//
// Стадия читает СОСЕДЕЙ текущего кадра, поэтому работает в режиме шва MosaicStageAccess::ReadNeighbours: вход — только
// чтение, выход — другой буфер, и в него пишется КАЖДЫЙ пиксель (ячейки покрывают плоскость, стороны чётные).
//
// Окрестность 3×3 своего цвета (шаг 2 пикселя) читается прямо из буфера входа. Плитка в shared-памяти с барьером
// (прежняя форма, группа 8×8) на Adreno 740 была медленнее при битово том же ответе: «ближайший» 18,1 → 15,5 мс прохода,
// Catmull–Rom 44,2 → 40,5 мс без плитки группой 32×2 (стенд `temporal_ablation`, пакет H сессии 05; так же и 16a:
// плитки с ореолом этот GPU не ускоряют). Соседи за краем кадра не читаются: годность соседа решают его координаты.
//
// Включающий .comp задаёт точность значений памяти (TEMPORAL_MEMORY_F16 или нет) и включает этот файл.
#extension GL_GOOGLE_include_directive : require

layout(local_size_x_id = 0, local_size_y_id = 1, local_size_z = 1) in;

#define PLANE_IN_BINDING 0
#define PLANE_OUT_BINDING 1
#define TEMPORAL_MEMORY_IN_BINDING 2
#define TEMPORAL_COUNT_IN_BINDING 3
#define TEMPORAL_MEMORY_OUT_BINDING 4
#define TEMPORAL_COUNT_OUT_BINDING 5
#define TEMPORAL_FRAME_BINDING 6
#define PLANE_MEANING_BINDING 7
#define LENS_SHADING_MAP_BINDING 8

layout(set = 0, binding = PLANE_IN_BINDING, std430) readonly buffer PlaneIn { float values[]; } plane_in;
layout(set = 0, binding = PLANE_OUT_BINDING, std430) writeonly buffer PlaneOut { float values[]; } plane_out;

#include "mosaic_plane_meaning.glsl"
#include "temporal_frame.glsl"
#include "temporal_memory.glsl"
#include "temporal_falloff.glsl"
#include "temporal_gain.glsl"

// Отсчёт плоскости (x, y) лежит внутри кадра.
bool inside_plane(ivec2 xy) {
#ifdef TEMPORAL_ABLATION_NO_BOUNDS_CHECK
    // Опыт цены (пакет H сессии 05): без проверки края — у края кадра ответ другой.
    return true;
#else
    return xy.x >= 0 && xy.y >= 0 && uint(xy.x) < temporal_width() && uint(xy.y) < temporal_height();
#endif
}

// Значение отсчёта плоскости xy текущего кадра (xy — внутри кадра: вызывающий проверил inside_plane или это свой
// отсчёт).
float neighbour_value(ivec2 xy) {
    return plane_in.values[temporal_index(uvec2(xy))];
}

// Ширина коробки в сигмах при линейном сигнале окрестности `signal` (шаг 4).
float effective_box_width(float signal) {
    float multiplier = temporal_frame.knobs.w;
    float brightness = clamp(signal / temporal_frame.knobs_extra.x, 0.0, 1.0);
    return temporal_frame.knobs.y * (multiplier + (1.0 - multiplier) * brightness);
}

// Итог отсчёта: выход, значение памяти и число кадров со знаком метки насыщения.
struct FoldedSample {
    float output_value;
    float memory_value;
    float signed_count;
};

// Шаги 2–7 для доверенного отсчёта: зажатая история и число кадров.
vec2 clamp_and_count(uvec2 xy, float gain, float history, float history_count) {
    // Шаг 2: среднее и несмещённый разброс соседей своего цвета, двумя проходами (порядок — по строкам, как на CPU).
    ivec2 centre = ivec2(xy);
    float sum = 0.0;
    uint neighbours = 0u;
    for (int dy = -2; dy <= 2; dy += 2) {
        for (int dx = -2; dx <= 2; dx += 2) {
            ivec2 neighbour = centre + ivec2(dx, dy);
            if (inside_plane(neighbour)) {
                sum += neighbour_value(neighbour);
                neighbours += 1u;
            }
        }
    }
    float mean = sum / float(neighbours);
    float squares = 0.0;
    for (int dy = -2; dy <= 2; dy += 2) {
        for (int dx = -2; dx <= 2; dx += 2) {
            ivec2 neighbour = centre + ivec2(dx, dy);
            if (inside_plane(neighbour)) {
                float deviation = neighbour_value(neighbour) - mean;
                squares += deviation * deviation;
            }
        }
    }
    float local_variance = neighbours > 1u ? squares / float(neighbours - 1u) : 0.0;
    // Шаги 3–4: опорный разброс не ниже шума по модели, коробка в сигмах.
    float noise_variance = temporal_noise_variance(xy, mean, gain);
    float sigma = sqrt(max(local_variance, noise_variance));
    float half_width = effective_box_width(mean / gain) * sigma;
    // Шаг 5: зажим.
    float clamped = min(max(history, mean - half_width), mean + half_width);
    // Шаг 6: сдвиг зажима в сигмах → надёжность (σ = 0: 0 или бесконечность).
    float moved = abs(history - clamped);
    float rho;
    if (sigma > 0.0) {
        float displacement = moved / sigma;
        rho = temporal_reliability(displacement * displacement, temporal_frame.knobs.z);
    } else {
        rho = moved == 0.0 ? 1.0 : 0.0;
    }
    // Шаг 7: число кадров.
    float count = min(rho * history_count * temporal_frame.knobs.x + 1.0, temporal_accumulation_limit());
    return vec2(clamped, count);
}

FoldedSample fold_sample(uvec2 xy) {
    float current = neighbour_value(ivec2(xy));
    TemporalGainAndClip gain_and_clip = temporal_gain_and_clip(xy);
    float gain = gain_and_clip.gain;
    float clip_level = gain_and_clip.clip_level;
    bool current_untrusted = temporal_current_untrusted(current, gain, clip_level);
    TemporalHistory history = temporal_sample_history(xy);
    float ratio = temporal_exposure_ratio();
    float history_value = history.memory_value * gain * ratio;
    // Шаг 1 (как у кандидата 1): история не верна, если помечена насыщенной, при текущей экспозиции дошла бы до
    // насыщения (m·r) или выше обрезки текущего кадра.
    bool history_untrusted = history.marked_saturated
        || history.memory_value * ratio >= temporal_saturation_level()
        || history_value >= clip_level;
    bool trusted = history.present && !current_untrusted && !history_untrusted;
    float folded = current;
    float count = 1.0;
    if (trusted) {
        vec2 clamped_and_count = clamp_and_count(xy, gain, history_value, history.count);
        count = clamped_and_count.y;
        float history_weight = (count - 1.0) / count;
        folded = current + (clamped_and_count.x - current) * history_weight;
    }
    // Метка насыщения записанной памяти (written_saturation на CPU).
    bool saturated = current_untrusted || folded / gain >= temporal_saturation_level();
    FoldedSample result;
    result.output_value = folded;
    result.memory_value = folded / (gain * ratio);
    result.signed_count = temporal_signed_count(count, saturated);
    return result;
}

void main() {
    uvec2 cell = gl_GlobalInvocationID.xy;
    if (cell.x * 2u >= temporal_width() || cell.y * 2u >= temporal_height()) {
        return;
    }
    uvec2 origin = cell * 2u;
    FoldedSample samples[4];
    samples[0] = fold_sample(origin);
    samples[1] = fold_sample(origin + uvec2(1u, 0u));
    samples[2] = fold_sample(origin + uvec2(0u, 1u));
    samples[3] = fold_sample(origin + uvec2(1u, 1u));
    const uvec2 offsets[4] = uvec2[4](uvec2(0u, 0u), uvec2(1u, 0u), uvec2(0u, 1u), uvec2(1u, 1u));
    for (int slot = 0; slot < 4; ++slot) {
        plane_out.values[temporal_index(origin + offsets[slot])] = samples[slot].output_value;
    }
    temporal_memory_store_pair(origin, vec2(samples[0].memory_value, samples[1].memory_value),
                               vec2(samples[0].signed_count, samples[1].signed_count));
    temporal_memory_store_pair(origin + uvec2(0u, 1u), vec2(samples[2].memory_value, samples[3].memory_value),
                               vec2(samples[2].signed_count, samples[3].signed_count));
}
