// Сводка «уровней» (flight-recorder 01a, стадия `front_levels`, решение владельца FR22): общая для двух проходов, которые
// делают работу над уровнями — переднего прохода видоискателя (`viewfinder_front_awb_main.glsl`, шумодав выключен) и
// первого прохода слитого шумодава (`denoise-vulkan/shaders/fused_raw_hot_pack_main.glsl`, шумодав включён).
// Подключается ТОЛЬКО внутри `#ifdef SHADER_SUMMARY_BINDING` ПОСЛЕ объявления uniform-блока `front`
// (`ViewfinderFrontParams`: поле `front.white_and_gains.x` — белый уровень в КОДАХ сенсора). Механизм зон, shared-сложение,
// барьеры и заголовок буфера — `shader_summary.glsl` из `gpu-vulkan`; здесь — смысл пяти полей и их подсчёт.
//
// Единица стадии — ЯЧЕЙКА 2×2 выхода (одна нить = одна ячейка = одна рабочая группа-зона целиком, как у хвоста). Всё
// наблюдается по значениям, которые проход и так уже получил; картинку это не меняет.
//
// Поля (порядок = номер поля; имена зеркалят `FRONT_LEVELS_SUMMARY_FIELD_NAMES` в `front_pass/summary.rs`):
//   0 sensor_clipped_cells   — ячеек, где ХОТЬ ОДИН сырой отсчёт >= белого уровня сенсора (`front.white_and_gains.x`).
//                              При area-box уменьшении «сырой отсчёт» — максимум по всему боксу источника (считается и
//                              в варианте без AWB): пересвет хоть одного исходного пикселя бокса засчитывает ячейку;
//   1 below_black_cells      — ячеек, где хоть одно нормированное знаковое значение (после вычитания чёрного и деления
//                              на диапазон, ДО виньетирования) < 0: шум ниже чёрного, который проход сохраняет знаком;
//   2 wb_clipped_cells       — ячеек, где хоть в одной позиции баланс белого реально упёрся в потолок:
//                              `shaded_signed * wb > clip_level` (строго больше: значение, ровно равное потолку, не
//                              обрезано). `clip_level` — общий для ячейки потолок (1.0 или белое точки с виньетированием);
//   3 level_q1023_sum        — сумма `round(1023 * clamp(mean(4 итоговых значения ячейки), 0, 1))` по ячейкам.
//                              «Итоговые значения» — `min(shaded_signed * wb, clip_level)` четырёх позиций, то есть то,
//                              что проход отдаёт дальше (в переднем проходе — в картинку, в шумодаве — до деления на
//                              усиление);
//   4 shading_gain_q256_sum  — сумма `round(256 * mean(4 применённых усиления виньетирования))` по ячейкам (усиление 1,
//                              когда карты нет). Вклад одной ячейки ограничен `FRONT_LEVELS_SHADING_GAIN_Q256_CAP`.
//
// Запас `u32` (суммы по зоне обязаны помещаться в 32 бита, иначе молча завернутся): наибольший вклад одной ячейки —
// `FRONT_LEVELS_MAX_CELL_CONTRIBUTION` (то же число в Rust: `front_pass/summary.rs`, `MAX_CELL_CONTRIBUTION`; зону,
// в которой сумма могла бы переполниться, CPU не допускает — сетку отвергает при записи кадра).
//
// Обёртка `*_summary.comp` обязана задать `SHADER_SUMMARY_BINDING` и `SHADER_SUMMARY_FIELDS 5` до подключения тела.
#ifndef SHADER_SUMMARY_FIELDS
#error "обёртка сводки уровней обязана определить SHADER_SUMMARY_FIELDS 5"
#endif
#if SHADER_SUMMARY_FIELDS != 5
#error "у сводки уровней ровно 5 полей"
#endif
#include "shader_summary.glsl"

const uint FRONT_LEVELS_SENSOR_CLIPPED_CELLS = 0u;
const uint FRONT_LEVELS_BELOW_BLACK_CELLS = 1u;
const uint FRONT_LEVELS_WB_CLIPPED_CELLS = 2u;
const uint FRONT_LEVELS_LEVEL_Q1023_SUM = 3u;
const uint FRONT_LEVELS_SHADING_GAIN_Q256_SUM = 4u;

// Усиление виньетирования выше 16× считается как 16× (карта обязана быть конечной и >= 1, но сверху не ограничена):
// иначе сумма поля переполнила бы `u32`. Реальные карты — единицы.
const uint FRONT_LEVELS_SHADING_GAIN_Q256_CAP = 4096u;
// Наибольший вклад одной ячейки в любое поле (у яркости — 1023, у усиления — потолок выше).
const uint FRONT_LEVELS_MAX_CELL_CONTRIBUTION = FRONT_LEVELS_SHADING_GAIN_Q256_CAP;

// Наблюдения нити за её ячейкой; проход заполняет их по мере вычислений, в сводку они уходят одним `flush`.
struct FrontLevelsCellObservation {
    bool sensor_clipped;
    bool below_black;
    bool wb_clipped;
    float shading_gain_sum;
};

FrontLevelsCellObservation front_levels_cell = FrontLevelsCellObservation(false, false, false, 0.0);

// Сырые отсчёты ячейки по позициям: у 1:1 — сами коды, у area-box — максимум по боксу. Хоть один >= белого уровня.
void front_levels_summary_note_sensor(uvec4 raw_peak) {
    for (uint position = 0u; position < 4u; ++position) {
        if (float(raw_peak[position]) >= front.white_and_gains.x) {
            front_levels_cell.sensor_clipped = true;
        }
    }
}

// Одна позиция ячейки: `signed_linear` — знаковое нормированное значение до виньетирования, `unclipped_balanced` —
// `shaded_signed * wb` до `min` с потолком, `clip_level` — потолок ячейки, `shading_gain` — применённое усиление.
void front_levels_summary_note_position(
    float signed_linear,
    float unclipped_balanced,
    float clip_level,
    float shading_gain
) {
    if (signed_linear < 0.0) {
        front_levels_cell.below_black = true;
    }
    if (unclipped_balanced > clip_level) {
        front_levels_cell.wb_clipped = true;
    }
    front_levels_cell.shading_gain_sum += shading_gain;
}

// Конец ячейки: `balanced` — четыре итоговых значения. Сбрасывает наблюдения в накопители группы (нулевые вклады
// пропускает `shader_summary_add`). Звать только нитью, у которой есть ячейка внутри выхода.
void front_levels_summary_flush(vec4 balanced) {
    shader_summary_add(FRONT_LEVELS_SENSOR_CLIPPED_CELLS, front_levels_cell.sensor_clipped ? 1u : 0u);
    shader_summary_add(FRONT_LEVELS_BELOW_BLACK_CELLS, front_levels_cell.below_black ? 1u : 0u);
    shader_summary_add(FRONT_LEVELS_WB_CLIPPED_CELLS, front_levels_cell.wb_clipped ? 1u : 0u);
    float mean_level = clamp((balanced.x + balanced.y + balanced.z + balanced.w) * 0.25, 0.0, 1.0);
    shader_summary_add(FRONT_LEVELS_LEVEL_Q1023_SUM, uint(floor(mean_level * 1023.0 + 0.5)));
    float mean_gain = front_levels_cell.shading_gain_sum * 0.25;
    uint gain_q256 = uint(min(floor(mean_gain * 256.0 + 0.5), float(FRONT_LEVELS_SHADING_GAIN_Q256_CAP)));
    shader_summary_add(FRONT_LEVELS_SHADING_GAIN_Q256_SUM, gain_q256);
}
