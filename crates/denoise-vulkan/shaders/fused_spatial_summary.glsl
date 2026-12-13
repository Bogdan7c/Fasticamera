// Сводка пространственной чистки (flight-recorder 04, стадия `denoise_spatial`, слой `denoise`): проход 3b слитого
// шумодава, четыре варианта (`fused_spatial_{bilateral,bilateral3x3,chroma_half,chroma_half3x3}_cell_summary.comp`).
// Подключается ТОЛЬКО внутри `#ifdef SHADER_SUMMARY_BINDING` из `fused_spatial_main.glsl` после `fused_common.glsl`.
// Механизм зон — `shader_summary.glsl` из `gpu-vulkan`; здесь — смысл одиннадцати полей. Картинку это не меняет.
//
// Единица стадии — ЯЧЕЙКА 2×2 В СЕТКЕ ТЕКУЩЕГО КАДРА; группа 16×16 ячеек. Продуктовое умолчание 1080p60 — `chroma_half3x3`
// (Smart Chroma); у 4K60 пространственный проход выключен, сводки у него нет.
//
// «Изменение» (`*_change_*`) — на сколько проход сдвинул значение ячейки, в ЕДИНИЦАХ ШУМА этой ячейки (σ по модели шума,
// до масштаба силы), до защиты пересветов: `|Δ| / σ`. Для цвета — среднее по двум цветоразностным каналам, для яркости —
// сдвиг яркости Y. Значение ограничено `SSUM_CHANGE_CAP` = 16σ; фиксированная запятая 1/64σ.
//
// Поля (порядок = номер поля; имена зеркалят `DENOISE_SPATIAL_SUMMARY_FIELD_NAMES` в `fused/denoise_summary/fields.rs`):
//   0 bypass_cells              — ячеек, где проход ничего не делал и выдал вход как есть (только варианты chroma_half:
//                                 цвет выключен и яркость не чистится, то есть `chroma_strength == 0` и ячейка не «свежая»);
//   1 y_cleaned_cells           — ячеек, где чистилась яркость: у chroma_half — «свежие» ячейки с `fresh_luma_mix > 0`
//                                 при `luma_strength > 0` (Smart Chroma); у bilateral — все ячейки при `luma_strength != 0`;
//   2 n_lt3_cells               — ячеек с накоплением меньше трёх кадров (то же определение и тот же байт счёта, что у
//                                 `n_lt3_cells` стадии `denoise_readout`, поэтому множества совпадают);
//   3 clipped_kept_cells        — ячеек, где хоть один отсчёт оставлен как есть из-за пересвета (защита светов);
//   4 fresh_luma_mix_q255_sum   — сумма `round(255 × fresh_luma_mix)` (доля чистки яркости «свежей» ячейки; только
//                                 chroma_half, у bilateral 0);
//   5 n_eff_q2_sum              — сумма `round(2 × n_eff)`, `n_eff = max(накоплено кадров, 1)` (≤ 64 → вклад ≤ 128);
//   6 strength_scale_q64_sum    — сумма `round(64 × min(scale, 16))`: `scale` — итоговый множитель силы чистки ячейки
//                                 (свежесть, число кадров и тени вместе); больше 16 засчитывается как 16;
//   7 chroma_change_q64_sum     — сумма изменения цвета (σ, 1/64);
//   8 luma_change_q64_sum       — сумма изменения яркости (σ, 1/64);
//   9 chroma_change_q64_max     — наибольшее изменение цвета в зоне (поле «максимум»);
//  10 luma_change_q64_max       — наибольшее изменение яркости в зоне (поле «максимум»).
//
// Запас `u32`: наибольший вклад одной ячейки в поля-суммы — 1024 (16 × 64); зона 4K 1×1 — 2 073 600 ячеек → не больше
// 2,13·10⁹ < 4,29·10⁹ (запас ×2). Поля «максимум» переполнения не имеют. CPU проверяет запас при запросе.
#ifndef SHADER_SUMMARY_FIELDS
#error "обёртка сводки пространственной чистки обязана определить SHADER_SUMMARY_FIELDS 11"
#endif
#if SHADER_SUMMARY_FIELDS != 11
#error "у сводки пространственной чистки ровно 11 полей"
#endif
#ifndef SHADER_SUMMARY_MAX_FIELD_MASK
#error "обёртка сводки пространственной чистки обязана определить SHADER_SUMMARY_MAX_FIELD_MASK 0x600u (поля 9 и 10)"
#endif
#include "shader_summary.glsl"

const uint SSUM_BYPASS_CELLS = 0u;
const uint SSUM_Y_CLEANED_CELLS = 1u;
const uint SSUM_N_LT3_CELLS = 2u;
const uint SSUM_CLIPPED_KEPT_CELLS = 3u;
const uint SSUM_FRESH_LUMA_MIX_Q255_SUM = 4u;
const uint SSUM_N_EFF_Q2_SUM = 5u;
const uint SSUM_STRENGTH_SCALE_Q64_SUM = 6u;
const uint SSUM_CHROMA_CHANGE_Q64_SUM = 7u;
const uint SSUM_LUMA_CHANGE_Q64_SUM = 8u;
const uint SSUM_CHROMA_CHANGE_Q64_MAX = 9u;
const uint SSUM_LUMA_CHANGE_Q64_MAX = 10u;

// Предел изменения и множителя силы (в σ и в единицах множителя) и масштаб фиксированной запятой (1/64).
const float SSUM_CHANGE_CAP = 16.0;
const float SSUM_SCALE_CAP = 16.0;
const float SSUM_FIXED_POINT = 64.0;

// Наблюдения нити за её ячейкой; проход заполняет их по ходу, в сводку они уходят одним `flush` после тела.
bool ssum_active = false;
bool ssum_bypass = false;
bool ssum_y_cleaned = false;
bool ssum_clipped_kept = false;
float ssum_n_eff = 1.0;
float ssum_scale = 0.0;
float ssum_fresh_mix = 0.0;
float ssum_chroma_change = 0.0;
float ssum_luma_change = 0.0;

// Изменение в единицах σ → целое 1/64σ с ограничением.
uint ssum_fixed(float sigma_units) {
    return uint(min(sigma_units, SSUM_CHANGE_CAP) * SSUM_FIXED_POINT + 0.5);
}

// Запоминает сдвиг яркости и цвета ячейки: `luma_delta_dn` и `dcr`/`dcb` — DN, `sigma_*` — шум ячейки в DN.
void ssum_note_changes(float luma_delta_dn, float sigma_y, float dcr, float sigma_cr, float dcb, float sigma_cb) {
    ssum_luma_change = abs(luma_delta_dn) / sigma_y;
    ssum_chroma_change = 0.5 * (abs(dcr) / sigma_cr + abs(dcb) / sigma_cb);
}

// Складывает наблюдения нити в зону. Нить вне картинки (`ssum_active == false`) ничего не вносит.
void ssum_flush() {
    if (!ssum_active) {
        return;
    }
    shader_summary_add(SSUM_BYPASS_CELLS, ssum_bypass ? 1u : 0u);
    shader_summary_add(SSUM_Y_CLEANED_CELLS, ssum_y_cleaned ? 1u : 0u);
    shader_summary_add(SSUM_N_LT3_CELLS, ssum_n_eff < 3.0 ? 1u : 0u);
    shader_summary_add(SSUM_CLIPPED_KEPT_CELLS, ssum_clipped_kept ? 1u : 0u);
    shader_summary_add(SSUM_FRESH_LUMA_MIX_Q255_SUM, uint(clamp(ssum_fresh_mix, 0.0, 1.0) * 255.0 + 0.5));
    shader_summary_add(SSUM_N_EFF_Q2_SUM, uint(ssum_n_eff * 2.0 + 0.5));
    shader_summary_add(SSUM_STRENGTH_SCALE_Q64_SUM, uint(min(ssum_scale, SSUM_SCALE_CAP) * SSUM_FIXED_POINT + 0.5));
    uint chroma = ssum_fixed(ssum_chroma_change);
    uint luma = ssum_fixed(ssum_luma_change);
    shader_summary_add(SSUM_CHROMA_CHANGE_Q64_SUM, chroma);
    shader_summary_add(SSUM_LUMA_CHANGE_Q64_SUM, luma);
    shader_summary_max(SSUM_CHROMA_CHANGE_Q64_MAX, chroma);
    shader_summary_max(SSUM_LUMA_CHANGE_Q64_MAX, luma);
}
