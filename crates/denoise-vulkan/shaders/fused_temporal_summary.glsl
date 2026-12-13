// Сводка обновления памяти (flight-recorder 04, стадия `denoise_temporal`, слой `denoise`): проход 2 слитого шумодава
// (`fused_anchor_update_summary.comp`). Подключается ТОЛЬКО внутри `#ifdef SHADER_SUMMARY_BINDING` из
// `fused_anchor_update_main.glsl` после `fused_common.glsl`. Механизм зон, shared-сложение, барьеры и заголовок буфера —
// `shader_summary.glsl` из `gpu-vulkan`; здесь — смысл одиннадцати полей и их подсчёт. Картинку и память это не меняет.
//
// Единица стадии — ЯЧЕЙКА 2×2 В СЕТКЕ ЯКОРЯ (куда пишется новая память), а НЕ в сетке кадра: на кадре с движением ячейка
// якоря смотрит в другое место кадра. Группа — 16×16 нитей, но ВЫХОД группы — внутренняя плитка 14×14 ячеек (крайние нити
// — гало для проверки 3×3, они ничего не пишут и в сводку ничего не вносят). Поэтому запись журнала описывает группу как
// 14×14, а число групп — `ceil(cw/14) × ceil(ch/14)`.
//
// Режим кадра читается ИЗ UNIFORM-БЛОКА, как его видит сам шейдер: GPU-решатель совмещения мог ПОСЛЕ записи CPU
// пропатчить его (динамический откат `FallbackReset` → режим 1), и именно это значение определяет, что делала память.
//
// Поля (порядок = номер поля; имена зеркалят `DENOISE_TEMPORAL_SUMMARY_FIELD_NAMES` в `fused/denoise_summary/fields.rs`).
// Ячейка внутри кадра попадает РОВНО В ОДНО из полей 0 и 2..=8 (режим «откат» или одна из причин/итогов складывания);
// поле 1 — отметка режима «мягкая перевязка», она считается ДОПОЛНИТЕЛЬНО к итогу складывания этой же ячейки:
//   0 restart_cells        — режим 1 (откат на GPU или рестарт): память обновлена текущим кадром со счётом 1, истории нет;
//   1 rebase_cells         — режим 2 (мягкая перевязка якоря, в том числе перенос между сетками превью): ячейка
//                            учтена и здесь, и в одном из полей 2..=8;
//   2 full_trust_cells     — складывание, доверие полное (rho == 1): картинка согласуется с историей в пределах шума;
//   3 partial_trust_cells  — складывание, доверие частичное (0 < rho < 1): отличие на грани допуска;
//   4 rejected_cells       — историю ОТВЕРГЛИ (rho == 0, при этом отличие объяснимо моделью шума): объект сдвинулся,
//                            яркость изменилась, ошибка совмещения;
//   5 unexplained_cells    — историю отвергли, потому что модель шума не объясняет отличие (нулевая дисперсия при
//                            ненулевом различии) где-то в окне 3×3;
//   6 no_history_cells     — в этой ячейке якоря ещё нет истории (новая область, сдвиг окна): сохранён текущий кадр;
//   7 out_of_frame_cells   — ячейка якоря вне текущего кадра (проекция не попала): сохранена прежняя память;
//   8 saturated_cells      — история есть, но доверять нечему: все четыре отсчёта пересвечены (в кадре или в памяти);
//   9 accepted_d2_q64_sum  — сумма `round(64 × min(d2, ACCEPTED_D2_CAP))` по ячейкам с rho > 0; `d2` — средний квадрат
//                            отличия в сигмах, максимум из ячейки и окна 3×3 (как у проверки). Среднее по зоне =
//                            сумма / (64 × (full_trust_cells + partial_trust_cells)). Вне шума модели оно не обязано
//                            быть ≈ 1: считается `max(d2_cell, d2_patch)`;
//  10 weight_q1023_sum     — сумма `round(1023 × weight)` по ячейкам, где складывание вообще считалось (поля 2..=5):
//                            `weight` — доля истории в итоговом значении (0 — только кадр, → 1 — почти вся история).
//
// Запас `u32` (суммы по зоне обязаны помещаться в 32 бита): наибольший вклад одной ячейки — 1024 (`d2` ограничен
// `ACCEPTED_D2_CAP` = 16 → 16 × 64); зона 4K 1×1 — 1920×1080 = 2 073 600 ячеек → не больше 2,13·10⁹ < 4,29·10⁹ (запас ×2).
// CPU-сторона проверяет это при запросе (`MAX_CELL_CONTRIBUTION` в `fused/denoise_summary/fields.rs`).
// Выше предела `d2` ячейка засчитывается пределом: при строгости 2 (умолчание) доверие обнуляется при d2 ≥ 16, то есть
// предел только срезает хвост у сильно ужесточённых режимов.
#ifndef SHADER_SUMMARY_FIELDS
#error "обёртка сводки обновления памяти обязана определить SHADER_SUMMARY_FIELDS 11"
#endif
#if SHADER_SUMMARY_FIELDS != 11
#error "у сводки обновления памяти ровно 11 полей"
#endif
#include "shader_summary.glsl"

const uint TSUM_RESTART_CELLS = 0u;
const uint TSUM_REBASE_CELLS = 1u;
const uint TSUM_FULL_TRUST_CELLS = 2u;
const uint TSUM_PARTIAL_TRUST_CELLS = 3u;
const uint TSUM_REJECTED_CELLS = 4u;
const uint TSUM_UNEXPLAINED_CELLS = 5u;
const uint TSUM_NO_HISTORY_CELLS = 6u;
const uint TSUM_OUT_OF_FRAME_CELLS = 7u;
const uint TSUM_SATURATED_CELLS = 8u;
const uint TSUM_ACCEPTED_D2_Q64_SUM = 9u;
const uint TSUM_WEIGHT_Q1023_SUM = 10u;

// Ограничение `d2` для суммы (в сигмах²) и масштаб (1/64).
const float TSUM_ACCEPTED_D2_CAP = 16.0;
const float TSUM_D2_SCALE = 64.0;

// Наблюдения нити. `tsum_class` — поле итога (`TSUM_CLASS_NONE` — нить ничего не писала: гало, вне кадра).
const uint TSUM_CLASS_NONE = 0xffffffffu;
uint tsum_class = TSUM_CLASS_NONE;
uint tsum_d2_q64 = 0u;
uint tsum_weight_q1023 = 0u;

// Складывает наблюдения нити. `mode` — режим кадра из uniform-блока в том виде, в каком его видит шейдер.
void tsum_flush(uint mode) {
    if (tsum_class == TSUM_CLASS_NONE) {
        return;
    }
    shader_summary_add(tsum_class, 1u);
    shader_summary_add(TSUM_REBASE_CELLS, mode == 2u ? 1u : 0u);
    shader_summary_add(TSUM_ACCEPTED_D2_Q64_SUM, tsum_d2_q64);
    shader_summary_add(TSUM_WEIGHT_Q1023_SUM, tsum_weight_q1023);
}
