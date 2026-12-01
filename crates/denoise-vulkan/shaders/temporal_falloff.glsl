// Гладкая ступенька надёжности памяти, общая у кандидатов временного слоя. Двойник CPU —
// denoise_model::candidates::noise_check::reliability (там же — зачем гладкая, а не ступень).
//   1 при x ≤ s², 0 при x ≥ (2s)², между ними 1 − t²(3 − 2t), t = (x − s²) / (3s²) — умножениями, без smoothstep.
// Кандидат 1 подаёт средний квадрат отличия в сигмах (s — строгость), кандидат 2 — квадрат сдвига зажима в сигмах
// (s — порог сброса счёта).
#ifndef TEMPORAL_FALLOFF_GLSL
#define TEMPORAL_FALLOFF_GLSL

float temporal_reliability(float mean_square, float strictness) {
    float full = strictness * strictness;
    float none = 4.0 * full;
    if (mean_square <= full) {
        return 1.0;
    }
    if (mean_square >= none) {
        return 0.0;
    }
    float t = (mean_square - full) / (none - full);
    return 1.0 - t * t * (3.0 - 2.0 * t);
}

#endif
