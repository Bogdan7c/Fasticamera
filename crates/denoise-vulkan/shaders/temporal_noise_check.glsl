// Кандидат 1 временного слоя: накопление с проверкой отличия по модели шума. Строка в строку повторяет правило CPU
// denoise_model::candidates::noise_check (там — объяснение каждого шага и зачем) и запись рамки
// denoise_model::driver (память = выход / (g·r), метка насыщения). Одна нить — одна ячейка 2×2 плоскости.
//
// Плоскость текущего кадра нить читает и пишет ТОЛЬКО в своей ячейке, поэтому стадия работает «на месте»
// (MosaicStageAccess::InPlace): вход и выход — разные привязки, которые цепочка может указать на один буфер.
// Память читается выборкой по чужим ячейкам, поэтому память прошлого и этого кадра — РАЗНЫЕ буферы (пара по кругу).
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

// Всё об одном отсчёте ячейки, что нужно правилу и записи памяти.
struct CellSample {
    uvec2 xy;
    float current;
    float gain;
    bool current_untrusted;
    // Вкладчик проверки (шаг 1): история есть, ни она, ни текущее не обрезаны и не насыщены.
    bool trusted;
    // История в единицах плоскости текущего кадра (m·g·r) и её число кадров.
    float history;
    float history_count;
};

CellSample read_cell_sample(uvec2 xy) {
    CellSample entry;
    entry.xy = xy;
    entry.current = plane_in.values[temporal_index(xy)];
    TemporalGainAndClip gain_and_clip = temporal_gain_and_clip(xy);
    entry.gain = gain_and_clip.gain;
    float clip_level = gain_and_clip.clip_level;
    entry.current_untrusted = temporal_current_untrusted(entry.current, entry.gain, clip_level);
    TemporalHistory history = temporal_sample_history(xy);
    float ratio = temporal_exposure_ratio();
    entry.history = history.memory_value * entry.gain * ratio;
    entry.history_count = history.count;
    // История не верна, если помечена насыщенной при записи, при текущей экспозиции дошла бы до насыщения (m·r)
    // или выше обрезки текущего кадра (HistoryReader::read и WarpedHistory::clip на CPU).
    bool history_untrusted = history.marked_saturated
        || history.memory_value * ratio >= temporal_saturation_level()
        || entry.history >= clip_level;
    entry.trusted = history.present && !entry.current_untrusted && !history_untrusted;
    return entry;
}

// Строгость ячейки со средним линейным сигналом истории `signal` (шаг 4).
float effective_strictness(float signal) {
    float multiplier = temporal_frame.knobs.z;
    float brightness = clamp(signal / temporal_frame.knobs.w, 0.0, 1.0);
    return temporal_frame.knobs.y * (multiplier + (1.0 - multiplier) * brightness);
}

// ---- Ячейка: четыре именованных отсчёта, без локальных массивов и циклов по отсчётам ----
// Прежняя форма держала отсчёты в массивах (`CellSample samples[4]`, `float outputs[4]`, …) и обходила их циклами со
// `continue`; glslc -O такие циклы не разворачивает, и массивы с индексом из цикла доходят до драйвера (видно в
// SPIR-V). На Adreno 740 прежняя форма стоила 125,8 мс прохода (f16, ближайший, 4096×3072), эта — 14,3 мс при битово
// том же ответе (стенд `temporal_ablation`, пакет H сессии 05). Вероятная причина — массивы в памяти нити вместо
// регистров (счётчиков компилятора Adreno у нас нет, это вывод по цене, не по дизассемблеру). Правило: в шейдерах
// слоя — без локальных массивов отсчётов с индексом из цикла.

// Сумма шагов 2–3 по вкладчикам ячейки.
struct CellCheck {
    float chi_square;
    float linear_signal;
    uint contributors;
    bool unexplained;
};

// Шаги 2–3 для одного отсчёта: добавить его в проверку, если он вкладчик.
void add_to_check(inout CellCheck check, CellSample entry) {
    if (!entry.trusted) {
        return;
    }
    float single_frame = temporal_noise_variance(entry.xy, entry.history, entry.gain);
    float denominator = single_frame * (1.0 + 1.0 / entry.history_count);
    float difference = entry.current - entry.history;
    if (denominator > 0.0) {
        check.chi_square += difference * difference / denominator;
    } else if (difference != 0.0) {
        // Нулевая дисперсия и ненулевое отличие: шумом не объяснить (бесконечность на CPU).
        check.unexplained = true;
    }
    check.linear_signal += entry.history / entry.gain;
    check.contributors += 1u;
}

// Шаг 6 и запись для одного отсчёта: выход, память = выход / (g·r), число кадров со знаком метки насыщения.
struct CellFold {
    float output_value;
    float memory_value;
    float signed_count;
};

CellFold fold_entry(CellSample entry, float rho, float strength, float limit, float ratio) {
    float current = entry.current;
    float folded = current;
    float count = 1.0;
    if (entry.trusted) {
        count = min(rho * entry.history_count * strength + 1.0, limit);
        float history_weight = (count - 1.0) / count;
        folded = current + (entry.history - current) * history_weight;
    }
    // Метка насыщения записанной памяти (written_saturation на CPU).
    bool saturated = entry.current_untrusted || folded / entry.gain >= temporal_saturation_level();
    CellFold result;
    result.output_value = folded;
    result.memory_value = folded / (entry.gain * ratio);
    result.signed_count = temporal_signed_count(count, saturated);
    return result;
}

// Ячейка 2×2 с углом `origin`: прочитать четыре отсчёта, проверить ячейку, сложить и записать.
void fold_cell(uvec2 origin) {
    CellSample top_left = read_cell_sample(origin);
    CellSample top_right = read_cell_sample(origin + uvec2(1u, 0u));
    CellSample bottom_left = read_cell_sample(origin + uvec2(0u, 1u));
    CellSample bottom_right = read_cell_sample(origin + uvec2(1u, 1u));

    CellCheck check = CellCheck(0.0, 0.0, 0u, false);
    add_to_check(check, top_left);
    add_to_check(check, top_right);
    add_to_check(check, bottom_left);
    add_to_check(check, bottom_right);
    float rho = 0.0;
    if (check.contributors > 0u && !check.unexplained) {
        float count = float(check.contributors);
        rho = temporal_reliability(check.chi_square / count, effective_strictness(check.linear_signal / count));
    }

    float strength = temporal_frame.knobs.x;
    float limit = temporal_accumulation_limit();
    float ratio = temporal_exposure_ratio();
    CellFold fold_top_left = fold_entry(top_left, rho, strength, limit, ratio);
    CellFold fold_top_right = fold_entry(top_right, rho, strength, limit, ratio);
    CellFold fold_bottom_left = fold_entry(bottom_left, rho, strength, limit, ratio);
    CellFold fold_bottom_right = fold_entry(bottom_right, rho, strength, limit, ratio);
    plane_out.values[temporal_index(top_left.xy)] = fold_top_left.output_value;
    plane_out.values[temporal_index(top_right.xy)] = fold_top_right.output_value;
    plane_out.values[temporal_index(bottom_left.xy)] = fold_bottom_left.output_value;
    plane_out.values[temporal_index(bottom_right.xy)] = fold_bottom_right.output_value;
    temporal_memory_store_pair(origin, vec2(fold_top_left.memory_value, fold_top_right.memory_value),
                               vec2(fold_top_left.signed_count, fold_top_right.signed_count));
    temporal_memory_store_pair(origin + uvec2(0u, 1u), vec2(fold_bottom_left.memory_value, fold_bottom_right.memory_value),
                               vec2(fold_bottom_left.signed_count, fold_bottom_right.signed_count));
}

void main() {
    uvec2 cell = gl_GlobalInvocationID.xy;
    if (cell.x * 2u >= temporal_width() || cell.y * 2u >= temporal_height()) {
        return;
    }
    uvec2 origin = cell * 2u;
    fold_cell(origin);
}
