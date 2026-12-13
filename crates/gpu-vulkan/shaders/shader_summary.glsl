// «Сводка шейдера» (flight-recorder 01a): несколько чисел на кадр, которые стадия считает сама по ходу работы и
// складывает в буфер сводки по зонам кадра. Механизм не знает смысла чисел: стадия сама решает, что такое поле
// `0..SHADER_SUMMARY_FIELDS`, а CPU-сторона (`gpu_vulkan::shader_summary`) знает только имена и число полей.
//
// ЗАГОЛОВОК — НЕ ШЕЙДЕР: файл только подключается через `#include` (расширение `.glsl`, build.rs его как точку
// входа не компилирует). Включающий файл ДО `#include` обязан задать:
//   * `SHADER_SUMMARY_BINDING` — номер привязки буфера сводки (следующий за всеми прочими привязками варианта);
//   * `SHADER_SUMMARY_FIELDS`  — число полей на зону ЛИТЕРАЛОМ (не константой специализации: размер массива shared
//                                 через специализацию на Adreno 740 меняет склейку fma, решение 16a).
// Необязательно, ДО `#include`:
//   * `SHADER_SUMMARY_MAX_FIELD_MASK` — битовая маска полей «максимум» (бит `i` = поле `i`), ЛИТЕРАЛ `uint` (например
//                                 `0x180u`). Такие поля копятся не суммой, а наибольшим значением: `shader_summary_max()`
//                                 и `shader_summary_min_below()`. Маска обязана совпасть с видами полей на Rust-стороне
//                                 (`SummaryFields::max_field_mask`). Не задана — все поля суммы, а шейдер собирается
//                                 ровно тем же кодом, что и до появления «максимума» (SPIR-V близнецов не меняется).
//
// # Раскладка буфера (std430, слова `uint`)
//   [0] columns — колонок зон; 0 означает «сводка выключена»: ВСЕ помощники ниже тогда не делают ничего;
//   [1] rows — строк зон;
//   [2] fields — полей на зону (должно совпасть с `SHADER_SUMMARY_FIELDS`, иначе сводка считается выключенной:
//       безопаснее не писать, чем писать со сбитым шагом);
//   [3..8] — «слова стадии» (`SHADER_SUMMARY_STAGE_WORDS` = 5): параметры, которые стадия кладёт в заголовок для своего
//       шейдера (механизм их смысла не знает; шейдер читает `shader_summary_stage_word(i)`); по умолчанию нули;
//   [8 + zone * FIELDS + field] — накопители; `zone = row * columns + column`.
// Заголовок пишет CPU командой `vkCmdUpdateBuffer`, накопители обнуляет `vkCmdFillBuffer` перед проходом.
//
// # Зона и рабочая группа
// Зона рабочей группы целиком определяется её номером в dispatch:
//   column = gl_WorkGroupID.x * columns / gl_NumWorkGroups.x,  row = gl_WorkGroupID.y * rows / gl_NumWorkGroups.y.
// Вся рабочая группа лежит в ОДНОЙ зоне, поэтому сложение идёт в два этапа: атомики в shared-памяти группы, затем
// одна глобальная `atomicAdd` на ненулевое поле на группу (быстрый путь AWB, проверен на Adreno 740 в сессии 16a;
// `subgroupAdd` на Adreno дорог — не использовать). У поля «максимум» оба этапа — `atomicMax` (по `uint`, на
// shared-переменной и на буфере; `atomicMax(inout uint, uint)` есть в базовом GLSL 4.50).
//
// # Виды полей
//   * сумма (по умолчанию) — `shader_summary_add(field, value)`; итог зоны — сумма вкладов;
//   * максимум — `shader_summary_max(field, value)`; итог зоны — наибольший вклад (0, если вкладов не было);
//   * минимум «снизу ограниченный» — `shader_summary_min_below(field, value, cap)`: поле копится КАК максимум от
//     `cap - min(value, cap)`, поэтому в буфере лежит перевёрнутое число. Его раскодирует Rust-сторона при чтении
//     (`натуральное = cap - накопленное`): пустая зона (вкладов не было) даёт `cap` — «не меньше предела». Константа
//     `cap` общая у шейдера и Rust, стадия держит её в одном месте и проверяет тестом. CPU обязан урезать сетку до числа групп (`columns <= groups.x`,
// `rows <= groups.y`) — этим занимается `SummaryZoneMap`.
//
// # Что обязан соблюдать вызывающий шейдер
//   1. Однородный поток управления: `shader_summary_group_begin()` и `shader_summary_group_end()` обязана вызвать
//      КАЖДАЯ нить группы — внутри них `barrier()`. Никакого раннего `return` до `end()`: нити вне картинки
//      просто не добавляют вклад (флаг `in_range`), но доходят до `end()`.
//   2. Размер рабочей группы не меньше `SHADER_SUMMARY_FIELDS` нитей (поле `i` обнуляется и сбрасывается нитью `i`).
//   3. Вклады — целые числа, суммы по зоне обязаны помещаться в `uint` (32 бита): переполнение молча заворачивается.
//      За оценку максимума отвечает стадия (она знает вес одной единицы).
//   4. Порядок: begin() → любое число add() → end(). `add()` вне пары begin()/end() не определён.

#ifndef SHADER_SUMMARY_GLSL
#define SHADER_SUMMARY_GLSL

#ifndef SHADER_SUMMARY_BINDING
#error "перед #include \"shader_summary.glsl\" задайте SHADER_SUMMARY_BINDING"
#endif
#ifndef SHADER_SUMMARY_FIELDS
#error "перед #include \"shader_summary.glsl\" задайте SHADER_SUMMARY_FIELDS (литерал)"
#endif

layout(set = 0, binding = SHADER_SUMMARY_BINDING, std430) buffer ShaderSummaryBuffer {
    uint words[];
} shader_summary;

// Слов заголовка перед накопителями (зеркало `SUMMARY_HEADER_WORDS` в Rust).
const uint SHADER_SUMMARY_HEADER_WORDS = 8u;
// Слов стадии в заголовке `[3..8]` (зеркало `SUMMARY_STAGE_WORDS` в Rust).
const uint SHADER_SUMMARY_STAGE_WORDS = 5u;
// Номер первого слова стадии в заголовке.
const uint SHADER_SUMMARY_FIRST_STAGE_WORD = 3u;

// Накопители группы: поле `i` копится здесь атомиками нитей группы и сбрасывается в буфер одной `atomicAdd`.
shared uint shader_summary_group_sums[SHADER_SUMMARY_FIELDS];

// Включена ли сводка — решается один раз в `begin()` и дальше читается из регистра (не из памяти).
bool shader_summary_is_on = false;

// Сводка включена: колонки заданы (не 0) и шаг полей совпадает с вариантом шейдера. Однородна для группы
// (заголовок во время dispatch не меняется).
bool shader_summary_enabled() {
    return shader_summary.words[0] != 0u && shader_summary.words[2] == uint(SHADER_SUMMARY_FIELDS);
}

// Слово стадии `index` (`0 <= index < SHADER_SUMMARY_STAGE_WORDS`) как есть; вещественные параметры стадия кладёт
// битами и читает `uintBitsToFloat`. Звать только при включённой сводке (иначе заголовок — не сводки).
uint shader_summary_stage_word(uint index) {
    return shader_summary.words[SHADER_SUMMARY_FIRST_STAGE_WORD + index];
}

// Номер зоны этой рабочей группы (формула в шапке файла). Звать только при включённой сводке.
uint shader_summary_zone_index() {
    uint columns = shader_summary.words[0];
    uint rows = shader_summary.words[1];
    uint zone_column = gl_WorkGroupID.x * columns / gl_NumWorkGroups.x;
    uint zone_row = gl_WorkGroupID.y * rows / gl_NumWorkGroups.y;
    return zone_row * columns + zone_column;
}

// Начало работы группы: решает «включено», обнуляет накопители группы. Звать ВСЕМИ нитями группы.
void shader_summary_group_begin() {
    shader_summary_is_on = shader_summary_enabled();
    if (shader_summary_is_on) {
        if (gl_LocalInvocationIndex < uint(SHADER_SUMMARY_FIELDS)) {
            shader_summary_group_sums[gl_LocalInvocationIndex] = 0u;
        }
        barrier();
    }
}

// Вклад нити в поле `field` (`0 <= field < SHADER_SUMMARY_FIELDS`). Нулевой вклад пропускается: атомик не нужен.
void shader_summary_add(uint field, uint value) {
    if (shader_summary_is_on && value != 0u) {
        atomicAdd(shader_summary_group_sums[field], value);
    }
}

#ifdef SHADER_SUMMARY_MAX_FIELD_MASK
// Вклад нити в поле «максимум» `field`: в накопителе группы остаётся наибольшее значение. Нулевой вклад пропускается
// (ноль — нейтральный элемент максимума).
void shader_summary_max(uint field, uint value) {
    if (shader_summary_is_on && value != 0u) {
        atomicMax(shader_summary_group_sums[field], value);
    }
}

// Вклад нити в поле «минимум, не больше `cap`» (см. шапку): значение `value` учитывается как `cap - min(value, cap)`
// в поле «максимум». Звать только для поля, чей бит стоит в `SHADER_SUMMARY_MAX_FIELD_MASK`.
void shader_summary_min_below(uint field, uint value, uint cap) {
    shader_summary_max(field, cap - min(value, cap));
}

// Поле `field` копится максимумом (бит в маске варианта)?
bool shader_summary_field_is_max(uint field) {
    return ((uint(SHADER_SUMMARY_MAX_FIELD_MASK) >> field) & 1u) != 0u;
}
#endif

// Конец работы группы: одна глобальная `atomicAdd` (поле суммы) или `atomicMax` (поле «максимум») на ненулевое поле.
// Звать ВСЕМИ нитями группы.
void shader_summary_group_end() {
    if (shader_summary_is_on) {
        barrier();
        if (gl_LocalInvocationIndex < uint(SHADER_SUMMARY_FIELDS)) {
            uint total = shader_summary_group_sums[gl_LocalInvocationIndex];
            if (total != 0u) {
                uint word = SHADER_SUMMARY_HEADER_WORDS
                    + shader_summary_zone_index() * uint(SHADER_SUMMARY_FIELDS) + gl_LocalInvocationIndex;
#ifdef SHADER_SUMMARY_MAX_FIELD_MASK
                if (shader_summary_field_is_max(gl_LocalInvocationIndex)) {
                    atomicMax(shader_summary.words[word], total);
                } else {
                    atomicAdd(shader_summary.words[word], total);
                }
#else
                atomicAdd(shader_summary.words[word], total);
#endif
            }
        }
    }
}

#endif
