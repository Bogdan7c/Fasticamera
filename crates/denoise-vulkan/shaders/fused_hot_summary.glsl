// Сводка поиска горячих пикселей (flight-recorder 04, стадия `denoise_hot`, слой `denoise`): общая для обоих вариантов
// прохода 1b (`fused_hot_detect_summary.comp`, `fused_hot_detect_f16_summary.comp`).
// Подключается ТОЛЬКО внутри `#ifdef SHADER_SUMMARY_BINDING` из `fused_hot_detect_main.glsl` после `fused_common.glsl`.
// Механизм зон, shared-сложение, барьеры и заголовок буфера — `shader_summary.glsl` из `gpu-vulkan`; здесь — смысл
// девяти полей и их подсчёт. Картинку и список патчей это не меняет: всё наблюдается по решениям, которые проход и так
// принял.
//
// Единица стадии — ЯЧЕЙКА 2×2 (одна нить = одна ячейка; зона = группа 32×2 ячеек, склеенная по формуле зон). Поля,
// «в пикселях», считают отсчёты сенсора внутри ячейки (до 4 на ячейку).
//
// Поля (порядок = номер поля; имена зеркалят `DENOISE_HOT_SUMMARY_FIELD_NAMES` в `fused/denoise_summary/fields.rs`):
//   0 suspect_cells        — ячеек с хотя бы одним подозрительным отсчётом, то есть дошедших до полной проверки. Если
//                            статическая карта дефектов активна, подозрительны ВСЕ ячейки (быстрый отсев по соседям
//                            отключён) — это не «много горячих», а режим проверки;
//   1 suspect_px           — подозрительных отсчётов (по маске быстрого отсева, до 4 на ячейку);
//   2 replaced_px          — отсчётов, которые проход решил заменить медианой соседей (статическая карта ИЛИ горячий/
//                            холодный без поддержки). Решение, а не факт изменения значения;
//   3 hot_px               — отсчётов, признанных «горячими» (выше соседей на hot_sigma); карта дефектов их не считает;
//   4 cold_px              — отсчётов, признанных «холодными» (ниже соседей на cold_sigma);
//   5 kept_by_support_px   — горячих/холодных, которых проход ОСТАВИЛ: их поддерживает окружение (настоящая деталь —
//                            звезда, блик, край) или это пересвет рядом с клиппингом;
//   6 static_map_px        — отсчётов, заменённых по статической карте дефектов сенсора;
//   7 patched_cells        — ячеек, чей патч записан в список для прохода 1c (хоть один отсчёт реально изменился);
//   8 patch_overflow_cells — ячеек, чей патч НЕ влез в список (`MAX_HOT_PATCHES`): замена потеряна, горячий пиксель
//                            остался в кадре. Любое ненулевое значение — дефект ёмкости списка.
//
// Запас `u32`: наибольший вклад одной ячейки в любое поле — 4 (отсчётов в ячейке), зона 4K 1×1 (1920×1080 ячеек) даёт
// не больше 4 × 2 073 600 ≈ 8,3·10⁶ — запас более чем в 500 раз.
#ifndef SHADER_SUMMARY_FIELDS
#error "обёртка сводки поиска горячих пикселей обязана определить SHADER_SUMMARY_FIELDS 9"
#endif
#if SHADER_SUMMARY_FIELDS != 9
#error "у сводки поиска горячих пикселей ровно 9 полей"
#endif
#include "shader_summary.glsl"

const uint FHP_SUMMARY_SUSPECT_CELLS = 0u;
const uint FHP_SUMMARY_SUSPECT_PX = 1u;
const uint FHP_SUMMARY_REPLACED_PX = 2u;
const uint FHP_SUMMARY_HOT_PX = 3u;
const uint FHP_SUMMARY_COLD_PX = 4u;
const uint FHP_SUMMARY_KEPT_BY_SUPPORT_PX = 5u;
const uint FHP_SUMMARY_STATIC_MAP_PX = 6u;
const uint FHP_SUMMARY_PATCHED_CELLS = 7u;
const uint FHP_SUMMARY_PATCH_OVERFLOW_CELLS = 8u;

// Наблюдения нити за её ячейкой: проход заполняет их по ходу решений, в сводку они уходят одним `flush` после тела.
struct FhpObservation {
    uint suspect_px;
    uint replaced_px;
    uint hot_px;
    uint cold_px;
    uint kept_px;
    uint static_px;
    uint patched_cells;
    uint overflow_cells;
};

FhpObservation fhp_obs = FhpObservation(0u, 0u, 0u, 0u, 0u, 0u, 0u, 0u);

// Складывает наблюдения нити в зону. Нить вне картинки и нить без подозрений ничего не наблюдали — нули пропускаются.
void fhp_summary_flush() {
    shader_summary_add(FHP_SUMMARY_SUSPECT_CELLS, fhp_obs.suspect_px != 0u ? 1u : 0u);
    shader_summary_add(FHP_SUMMARY_SUSPECT_PX, fhp_obs.suspect_px);
    shader_summary_add(FHP_SUMMARY_REPLACED_PX, fhp_obs.replaced_px);
    shader_summary_add(FHP_SUMMARY_HOT_PX, fhp_obs.hot_px);
    shader_summary_add(FHP_SUMMARY_COLD_PX, fhp_obs.cold_px);
    shader_summary_add(FHP_SUMMARY_KEPT_BY_SUPPORT_PX, fhp_obs.kept_px);
    shader_summary_add(FHP_SUMMARY_STATIC_MAP_PX, fhp_obs.static_px);
    shader_summary_add(FHP_SUMMARY_PATCHED_CELLS, fhp_obs.patched_cells);
    shader_summary_add(FHP_SUMMARY_PATCH_OVERFLOW_CELLS, fhp_obs.overflow_cells);
}
