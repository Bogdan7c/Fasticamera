// Память временного слоя на GPU: значения (линейный сигнал сенсора при опорной экспозиции, m = плоскость / (g·r)),
// карта «сколько кадров сложилось» с меткой насыщения и выборка истории только по своему цвету — двойник
// denoise_model::sampler (sample_history). Раскладку буферов держит Rust: denoise-vulkan/src/layout.rs.
//
// # Раскладка (по строкам, ширина плоскости чётная)
//   значения F32  — float на отсчёт;
//   значения F16  — uint на ПАРУ соседних по строке отсчётов (2k, 2k + 1): f16 с округлением к ближайшему чётному
//                   (temporal_f32_to_f16; младшая половина — 2k);
//   карта         — так же парами f16 в uint: n ≥ 1 — кадров сложилось, ЗНАК — метка насыщения (−n — значение
//                   памяти записано из насыщенного или обрезанного отсчёта), 0 — памяти нет. Знак свободен, потому
//                   что n ≥ 1 всегда; −0 не возникает (0 пишется только «памяти нет», и без метки).
// Пакетная f16 читается и пишется словами 32 бит: 16-битный доступ к storage-буферам (storageBuffer16BitAccess)
// не нужен. Нить пишет свою ячейку 2×2, то есть ровно по одному слову на строку ячейки — гонок по словам нет.
//
// Включающий файл ДО #include задаёт привязки (set 0) тех буферов, которые ему нужны:
//   TEMPORAL_MEMORY_IN_BINDING, TEMPORAL_COUNT_IN_BINDING    — память прошлого кадра (только чтение);
//   TEMPORAL_MEMORY_OUT_BINDING, TEMPORAL_COUNT_OUT_BINDING  — память этого кадра (только запись);
// и TEMPORAL_MEMORY_F16 для значений в f16. Выборка требует пару «вход», запись — пару «выход».
#ifndef TEMPORAL_MEMORY_GLSL
#define TEMPORAL_MEMORY_GLSL

#ifdef TEMPORAL_MEMORY_F16
#define TEMPORAL_MEMORY_WORD uint
#else
#define TEMPORAL_MEMORY_WORD float
#endif

// Перевод f32 → f16 целочисленными операциями, а не packHalf2x16 (обратный — ниже, temporal_f16_to_f32). Причина —
// у встроенных функций округление и денормали не заданы спецификацией: RADV (AMD) пакует с округлением к нулю
// (v_cvt_pkrtz), и рекурсивная память копила сдвиг вниз ≈ полшага f16 за кадр (тест неподвижного шума поймал
// −0,025σ на 12 кадрах);
// Adreno сбрасывает денормали f16 в ноль. Здесь — округление к ближайшему чётному (как round_to_f16 эталона) и
// денормали честно на любом GPU. Цена — десяток целочисленных операций на отсчёт при упоре в полосу памяти.
uint temporal_f32_to_f16(float value) {
    uint bits = floatBitsToUint(value);
    uint sign = (bits >> 16u) & 0x8000u;
    uint magnitude = bits & 0x7fffffffu;
    if (magnitude >= 0x7f800000u) {
        // Бесконечность и не-число остаются собой (не-число — тихое).
        return sign | 0x7c00u | (magnitude > 0x7f800000u ? 0x0200u : 0u);
    }
    if (magnitude >= 0x477ff000u) {
        // ≥ 65520: округляется за наибольшее конечное f16 (65504).
        return sign | 0x7c00u;
    }
    if (magnitude < 0x38800000u) {
        // Меньше 2^−14 — денормаль f16: число шагов 2^−24, умножение на степень двойки точное.
        return sign | uint(roundEven(uintBitsToFloat(magnitude) * 16777216.0));
    }
    // Нормальное: смена смещения порядка 127 → 15, 10 бит мантиссы, остаток 13 бит — к ближайшему чётному
    // (перенос из мантиссы в порядок даёт верный следующий порядок).
    uint half_bits = (((magnitude >> 23u) - 112u) << 10u) | ((magnitude >> 13u) & 0x03ffu);
    uint rest = magnitude & 0x1fffu;
    if (rest > 0x1000u || (rest == 0x1000u && (half_bits & 1u) != 0u)) {
        half_bits += 1u;
    }
    return sign | half_bits;
}

// Распаковка f16 → f32. Нормальные числа, бесконечности и не-числа — встроенной unpackHalf2x16: перевод нормального
// f16 в f32 точен на любом GPU (спецификация не задаёт его только для денормалей). Денормали и ноль — целочисленно:
// Adreno сбрасывает их в ноль. Обе ветви считаются, ответ — выбором без ветки. Ответ тот же, что у полностью
// целочисленной распаковки (паритет и отпечатки на телефоне), а на Adreno 740 проход сложения дешевле на 11–20 %
// (стенд `temporal_ablation`, пакет H сессии 05: форма с веткой давала 7–13 %, выбор без ветки — ещё 6–11 %).
float temporal_f16_to_f32(uint half_bits) {
#ifdef TEMPORAL_ABLATION_HARDWARE_HALF_DECODE
    // Опыт цены: встроенная распаковка всего (денормали f16 на Adreno — в ноль: ответ другой).
    return unpackHalf2x16(half_bits).x;
#else
    // Денормаль (и ноль): mantissa · 2^−24 — нормальное f32, точно; знак — свой (−0 остаётся −0).
    float magnitude = float(half_bits & 0x03ffu) * 5.9604644775390625e-8;
    float subnormal = (half_bits & 0x8000u) != 0u ? -magnitude : magnitude;
    return (half_bits & 0x7c00u) == 0u ? subnormal : unpackHalf2x16(half_bits).x;
#endif
}

// Половина `part` (0 — младшие 16 бит) слова пары.
float temporal_unpack_half(uint word, uint part) {
    return temporal_f16_to_f32((word >> (16u * part)) & 0xffffu);
}

uint temporal_pack_halves(vec2 values) {
    return temporal_f32_to_f16(values.x) | (temporal_f32_to_f16(values.y) << 16u);
}

#ifdef TEMPORAL_MEMORY_IN_BINDING
layout(set = 0, binding = TEMPORAL_MEMORY_IN_BINDING, std430) readonly buffer MemoryIn {
    TEMPORAL_MEMORY_WORD words[];
} memory_in;
layout(set = 0, binding = TEMPORAL_COUNT_IN_BINDING, std430) readonly buffer CountIn {
    uint words[];
} count_in;

// Значение памяти в отсчёте (x, y) плоскости памяти.
float temporal_memory_load(uvec2 xy) {
    uint index = xy.y * temporal_width() + xy.x;
#ifdef TEMPORAL_MEMORY_F16
    return temporal_unpack_half(memory_in.words[index >> 1u], index & 1u);
#else
    return memory_in.words[index];
#endif
}

// Число кадров со знаком метки насыщения в отсчёте (x, y) плоскости памяти.
float temporal_count_load(uvec2 xy) {
    uint index = xy.y * temporal_width() + xy.x;
    return temporal_unpack_half(count_in.words[index >> 1u], index & 1u);
}
#endif

#ifdef TEMPORAL_MEMORY_OUT_BINDING
layout(set = 0, binding = TEMPORAL_MEMORY_OUT_BINDING, std430) writeonly buffer MemoryOut {
    TEMPORAL_MEMORY_WORD words[];
} memory_out;
layout(set = 0, binding = TEMPORAL_COUNT_OUT_BINDING, std430) writeonly buffer CountOut {
    uint words[];
} count_out;

// Число кадров с меткой насыщения (знак).
float temporal_signed_count(float count, bool saturated) {
    return saturated ? -count : count;
}

// Записать строку ячейки: отсчёты (x, y) и (x + 1, y), x чётный.
void temporal_memory_store_pair(uvec2 xy, vec2 values, vec2 signed_counts) {
    uint index = xy.y * temporal_width() + xy.x;
#ifdef TEMPORAL_MEMORY_F16
    memory_out.words[index >> 1u] = temporal_pack_halves(values);
#else
    memory_out.words[index] = values.x;
    memory_out.words[index + 1u] = values.y;
#endif
    count_out.words[index >> 1u] = temporal_pack_halves(signed_counts);
}
#endif

#ifdef TEMPORAL_MEMORY_IN_BINDING
// Способ выборки (specialization constant 2): 0 — ближайший, 1 — билинейная, 2 — Catmull–Rom
// (denoise_model::HistorySampler). Константа на пайплайн: все три пайплайна создаются заранее.
// Наблюдение на Adreno 740: SPIR-V с литеральным способом (без веток других) стоил столько же (стенд
// `temporal_ablation`, пакет H сессии 05).
layout(constant_id = 2) const uint TEMPORAL_SAMPLER = 1u;
const uint TEMPORAL_SAMPLER_NEAREST = 0u;
const uint TEMPORAL_SAMPLER_BILINEAR = 1u;
const uint TEMPORAL_SAMPLER_CATMULL_ROM = 2u;

// Узлы одной оси: до 4 (Catmull–Rom), индексы — координаты ПЛОСКОСТИ памяти.
struct TemporalAxisTaps {
    uint index[4];
    float weight[4];
    uint count;
    // Узел, ближайший к точке (из него — число кадров истории, см. temporal_gather).
    uint nearest;
};

// Веса Catmull–Rom узлов k − 1, k, k + 1, k + 2 при дробной части t (те же формулы, что catmull_rom_weights).
vec4 temporal_catmull_rom_weights(float t) {
    float t2 = t * t;
    float t3 = t2 * t;
    return vec4(0.5 * (-t3 + 2.0 * t2 - t),
                0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
                0.5 * (-3.0 * t3 + 4.0 * t2 + t),
                0.5 * (t3 - t2));
}

// Узлы оси для координаты плоскости памяти `coordinate` и чётности цели `parity` (axis_taps на CPU).
// false — точка вне отрезка узлов подсетки цвета: памяти нет.
bool temporal_axis_taps(float coordinate, uint parity, uint plane_length, out TemporalAxisTaps taps) {
    uint nodes = (plane_length - parity + 1u) / 2u;
    float last = float(nodes - 1u);
    float subgrid = (coordinate - 0.5 - float(parity)) * 0.5;
    taps.count = 1u;
    taps.index[0] = 0u;
    taps.weight[0] = 1.0;
    taps.nearest = 0u;
    // `!(a && b)` ловит и NaN.
    if (!(subgrid >= 0.0 && subgrid <= last)) {
        return false;
    }
    float base_node = floor(subgrid);
    float fraction = subgrid - base_node;
    uint base = uint(base_node);
    taps.index[0] = 2u * base + parity;
    taps.nearest = taps.index[0];
    if (fraction == 0.0) {
        // Точное попадание: один узел, без арифметики весов.
        return true;
    }
    // Ближайший узел: половина — к следующему (как на CPU); fraction > 0 — узел base + 1 существует.
    taps.nearest = 2u * (fraction >= 0.5 ? base + 1u : base) + parity;
    if (TEMPORAL_SAMPLER == TEMPORAL_SAMPLER_NEAREST) {
        taps.index[0] = taps.nearest;
    } else if (TEMPORAL_SAMPLER == TEMPORAL_SAMPLER_BILINEAR) {
        taps.count = 2u;
        taps.weight[0] = 1.0 - fraction;
        taps.index[1] = 2u * (base + 1u) + parity;
        taps.weight[1] = fraction;
    } else {
        // Catmull–Rom: у края узел за краем — крайний узел.
        taps.count = 4u;
        vec4 weights = temporal_catmull_rom_weights(fraction);
        for (int offset = 0; offset < 4; ++offset) {
            int node = clamp(int(base) + offset - 1, 0, int(nodes) - 1);
            taps.index[offset] = 2u * uint(node) + parity;
            taps.weight[offset] = weights[offset];
        }
    }
    return true;
}

// История отсчёта цели в единицах памяти (до пересчёта экспозиции).
struct TemporalHistory {
    bool present;
    float memory_value;
    float count;
    bool marked_saturated;
};

// Сложить узлы обеих осей (gather на CPU): значение по весам, число кадров — у БЛИЖАЙШЕГО узла (наименьшее у узлов
// с весом раздувало сброшенную память на след выборки каждым кадром — квадраты на карте, пакет I сессии 05; см.
// denoise_model::sampler), метка — если помечен хоть один узел с весом; узел с весом без памяти (count = 0) — памяти
// нет (поэтому счёт читается у каждого узла с весом: проверка наличия).
TemporalHistory temporal_gather(TemporalAxisTaps taps_x, TemporalAxisTaps taps_y) {
    TemporalHistory history;
    history.present = false;
    history.memory_value = 0.0;
    history.count = 0.0;
    history.marked_saturated = false;
    if (taps_x.count == 1u && taps_y.count == 1u) {
        uvec2 node = uvec2(taps_x.index[0], taps_y.index[0]);
        float signed_count = temporal_count_load(node);
        history.present = signed_count != 0.0;
        history.memory_value = temporal_memory_load(node);
        history.count = abs(signed_count);
        history.marked_saturated = signed_count < 0.0;
        return history;
    }
    float value = 0.0;
    for (uint row = 0u; row < taps_y.count; ++row) {
        for (uint column = 0u; column < taps_x.count; ++column) {
            float weight = taps_x.weight[column] * taps_y.weight[row];
            if (weight == 0.0) {
                continue;
            }
            uvec2 node = uvec2(taps_x.index[column], taps_y.index[row]);
            float signed_count = temporal_count_load(node);
            if (signed_count == 0.0) {
                return history;
            }
            history.marked_saturated = history.marked_saturated || signed_count < 0.0;
            value += weight * temporal_memory_load(node);
        }
    }
    // Ближайший узел — среди узлов с весом (у всех них память есть, проверено выше): счёт ≥ 1.
    history.present = true;
    history.memory_value = value;
    history.count = abs(temporal_count_load(uvec2(taps_x.nearest, taps_y.nearest)));
    return history;
}

// История для отсчёта цели (x, y) текущего кадра (sample_history на CPU): при тождестве — тот же отсчёт памяти,
// иначе — гомография кадра и выборка по подсетке цвета цели.
TemporalHistory temporal_sample_history(uvec2 xy) {
    TemporalAxisTaps taps_x;
    TemporalAxisTaps taps_y;
    if (temporal_frame.shape.z == TEMPORAL_ALIGNMENT_IDENTITY) {
        taps_x.count = 1u;
        taps_x.index[0] = xy.x;
        taps_x.weight[0] = 1.0;
        taps_x.nearest = xy.x;
        taps_y.count = 1u;
        taps_y.index[0] = xy.y;
        taps_y.weight[0] = 1.0;
        taps_y.nearest = xy.y;
        return temporal_gather(taps_x, taps_y);
    }
    TemporalHistory absent;
    absent.present = false;
    absent.memory_value = 0.0;
    absent.count = 0.0;
    absent.marked_saturated = false;
    vec3 point = vec3(float(xy.x) + 0.5, float(xy.y) + 0.5, 1.0);
    float w = dot(temporal_frame.transform_row2.xyz, point);
    // За горизонтом гомографии (w ≤ 0) или нечисловой ответ — памяти нет.
    if (!(w > 0.0) || isinf(w)) {
        return absent;
    }
    float mapped_x = dot(temporal_frame.transform_row0.xyz, point) / w;
    float mapped_y = dot(temporal_frame.transform_row1.xyz, point) / w;
    if (!temporal_axis_taps(mapped_x, xy.x & 1u, temporal_width(), taps_x)
        || !temporal_axis_taps(mapped_y, xy.y & 1u, temporal_height(), taps_y)) {
        return absent;
    }
    return temporal_gather(taps_x, taps_y);
}
#endif

#endif
