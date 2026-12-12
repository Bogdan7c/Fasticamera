// «Сводка шейдера» (flight-recorder 01a): несколько чисел на кадр, которые стадия считает сама по ходу работы и
// складывает в буфер сводки по зонам кадра. Механизм не знает смысла чисел: стадия сама решает, что такое поле
// `0..SHADER_SUMMARY_FIELDS`, а CPU-сторона (`gpu_vulkan::shader_summary`) знает только имена и число полей.
//
// ЗАГОЛОВОК — НЕ ШЕЙДЕР: файл только подключается через `#include` (расширение `.glsl`, build.rs его как точку
// входа не компилирует). Включающий файл ДО `#include` обязан задать:
//   * `SHADER_SUMMARY_BINDING` — номер привязки буфера сводки (следующий за всеми прочими привязками варианта);
//   * `SHADER_SUMMARY_FIELDS`  — число полей на зону ЛИТЕРАЛОМ (не константой специализации: размер массива shared
//                                 через специализацию на Adreno 740 меняет склейку fma, решение 16a).
//
// # Раскладка буфера (std430, слова `uint`)
//   [0] columns — колонок зон; 0 означает «сводка выключена»: ВСЕ помощники ниже тогда не делают ничего;
//   [1] rows — строк зон;
//   [2] fields — полей на зону (должно совпасть с `SHADER_SUMMARY_FIELDS`, иначе сводка считается выключенной:
//       безопаснее не писать, чем писать со сбитым шагом);
//   [3..8] — резерв, нули;
//   [8 + zone * FIELDS + field] — накопители; `zone = row * columns + column`.
// Заголовок пишет CPU командой `vkCmdUpdateBuffer`, накопители обнуляет `vkCmdFillBuffer` перед проходом.
//
// # Зона и рабочая группа
// Зона рабочей группы целиком определяется её номером в dispatch:
//   column = gl_WorkGroupID.x * columns / gl_NumWorkGroups.x,  row = gl_WorkGroupID.y * rows / gl_NumWorkGroups.y.
// Вся рабочая группа лежит в ОДНОЙ зоне, поэтому сложение идёт в два этапа: атомики в shared-памяти группы, затем
// одна глобальная `atomicAdd` на ненулевое поле на группу (быстрый путь AWB, проверен на Adreno 740 в сессии 16a;
// `subgroupAdd` на Adreno дорог — не использовать). CPU обязан урезать сетку до числа групп (`columns <= groups.x`,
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

// Накопители группы: поле `i` копится здесь атомиками нитей группы и сбрасывается в буфер одной `atomicAdd`.
shared uint shader_summary_group_sums[SHADER_SUMMARY_FIELDS];

// Включена ли сводка — решается один раз в `begin()` и дальше читается из регистра (не из памяти).
bool shader_summary_is_on = false;

// Сводка включена: колонки заданы (не 0) и шаг полей совпадает с вариантом шейдера. Однородна для группы
// (заголовок во время dispatch не меняется).
bool shader_summary_enabled() {
    return shader_summary.words[0] != 0u && shader_summary.words[2] == uint(SHADER_SUMMARY_FIELDS);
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

// Конец работы группы: одна глобальная `atomicAdd` на ненулевое поле. Звать ВСЕМИ нитями группы.
void shader_summary_group_end() {
    if (shader_summary_is_on) {
        barrier();
        if (gl_LocalInvocationIndex < uint(SHADER_SUMMARY_FIELDS)) {
            uint total = shader_summary_group_sums[gl_LocalInvocationIndex];
            if (total != 0u) {
                uint word = SHADER_SUMMARY_HEADER_WORDS
                    + shader_summary_zone_index() * uint(SHADER_SUMMARY_FIELDS) + gl_LocalInvocationIndex;
                atomicAdd(shader_summary.words[word], total);
            }
        }
    }
}

#endif
