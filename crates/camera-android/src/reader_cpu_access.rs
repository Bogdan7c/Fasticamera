//! Нужен ли процессору доступ к буферам кадров reader-а (usage `AImageReader`).
//!
//! Рабочий конвейер читает RAW только на GPU: usage `GPU_SAMPLED_IMAGE`. Сборка REC (запись серий
//! кадров на диск) дополнительно читает байты буфера процессором, а для этого буфер должен быть
//! создан с `CPU_READ_RARELY` — добавить флаг потом нельзя. Поэтому выбор делается один раз, при
//! создании reader-а, и приходит из конфига, а не из места чтения.
//!
//! Модуль нейтральный: только выбор флагов, вызовов NDK здесь нет.

use serde::Deserialize;

use crate::tags;

/// Кто, кроме GPU, читает буферы кадров reader-а.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawReaderCpuAccess {
    /// Буфер читает только GPU (рабочий режим всех обычных сборок).
    #[default]
    GpuOnly,
    /// Буфер читают GPU и процессор (сборка REC: запись серий RAW на диск).
    GpuAndCpuRead,
}

/// Usage-флаги для `AImageReader_newWithUsage`.
///
/// Процессорное чтение включается, если его просит конфиг **или** взведена отладочная проба
/// «0 копий» (она читает первую строку каждого кадра). Флаг GPU стоит всегда.
pub fn reader_usage(cpu_access: RawReaderCpuAccess, probe_armed: bool) -> u64 {
    let wants_cpu_read = cpu_access == RawReaderCpuAccess::GpuAndCpuRead || probe_armed;
    if wants_cpu_read {
        tags::USAGE_GPU_SAMPLED_IMAGE | tags::USAGE_CPU_READ_RARELY
    } else {
        tags::USAGE_GPU_SAMPLED_IMAGE
    }
}

#[cfg(test)]
#[path = "reader_cpu_access_tests.rs"]
mod tests;
