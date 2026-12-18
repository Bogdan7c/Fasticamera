//! Нужен ли процессору доступ к буферам кадров reader-а (usage `AImageReader`).
//!
//! Рабочий конвейер читает RAW только на GPU: usage `GPU_SAMPLED_IMAGE`. Запись сцены RAW копирует байты буфера
//! процессором, а для этого буфер должен быть создан с `CPU_READ_RARELY` — добавить флаг потом нельзя. Поэтому выбор
//! делается один раз, при создании reader-а, и приходит из решения ПОТОКА кадров на этот `begin_stream`
//! (`StreamStart::cpu_read`, E100): включённый тумблер «RAW Scene» даёт чтение процессором на нужные потоки, не трогая
//! процесс целиком. Статического ключа конфига больше нет.
//!
//! Модуль нейтральный: только выбор флагов, вызовов NDK здесь нет.

use raw_frame_stream::CpuRead;

use crate::tags;

/// Usage-флаги для `AImageReader_newWithUsage` одного reader-а.
///
/// Процессорное чтение включается, если его решил поток кадров **или** взведена отладочная проба «0 копий» (она
/// читает первую строку каждого кадра). Флаг GPU стоит всегда.
pub fn reader_usage_for_stream(probe_armed: bool, stream_decision: CpuRead) -> u64 {
    if stream_decision.is_enabled() || probe_armed {
        tags::USAGE_GPU_SAMPLED_IMAGE | tags::USAGE_CPU_READ_RARELY
    } else {
        tags::USAGE_GPU_SAMPLED_IMAGE
    }
}

#[cfg(test)]
#[path = "reader_cpu_access_tests.rs"]
mod tests;
