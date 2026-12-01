//! Дополнительные факты строки стенда, которых нет у обычного замера цены (сессия 14o): паритет с эталоном, размер
//! картинки прибора, счётчик созданных пайплайнов, память GPU (`denoise` 05).
//!
//! Всё это лежит в ОДНОМ значении с умолчанием «ничего»: обычная работа, как и прежде, не знает про них, а новые поля
//! строки не требуют правки каждой подставной работы в тестах.

use serde::Serialize;

use isp_vulkan::saturation::GpuMemoryReport;

use super::pair_comparison::{PairGateCheck, PairPicture};
use super::parity_report::ParityOutcome;
use super::stage_parity::StageParityOutcome;

/// Размер картинки цветового прибора в пикселях, на котором мерила работа `scopes_*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PictureSizePx {
    /// Ширина картинки, пиксели.
    pub width: u32,
    /// Высота картинки, пиксели.
    pub height: u32,
}

impl PictureSizePx {
    /// Запись «ширинаxвысота» для компактной строки результата.
    pub fn compact(self) -> String {
        format!("{}x{}", self.width, self.height)
    }
}

/// Дополнительные факты строки; пустое значение — «нечего добавить».
#[derive(Debug, Clone, PartialEq, Default, Serialize)]
pub struct WorkloadExtras {
    /// Паритет GPU с CPU-эталоном (только работы `look_parity`).
    pub parity: Option<ParityOutcome>,
    /// Размер картинки прибора (только работы `scopes_*`): отчёт называет настоящий размер раздела.
    pub scope_picture: Option<PictureSizePx>,
    /// Сколько пайплайнов создано ПОСЛЕ конструктора работы, то есть за прогон (прогрев, окно, хвост): у видоискателя —
    /// большее из счёта кэша вариантов и чистого прироста живых пайплайнов, у остальных работ — чистый прирост (с 04a
    /// считается у всех работ исполнителя GPU). Должно быть 0: компиляция посреди сессии — остановка рендера
    /// (`saturation_bench.md`, 16a); больше нуля — нарушение строки `compiled_in_run` (`WorkloadRow::violation`).
    pub pipelines_created_during_run: Option<u64>,
    /// Картинка строки для пар «эталон и вариант» (04a): член пары без картинки — нарушение `no_picture`.
    pub pair_picture: PairPicture,
    /// Ворота пары у строки-варианта (`denoise` 05, пакет I): отличие сверх допуска пары — нарушение `pair_gate`.
    pub pair_gate: PairGateCheck,
    /// Память GPU работы по долям (`denoise` 05): только у строк групп, которые её пишут
    /// (`WorkloadGroup::reports_gpu_memory`); в строке результата — итог в МиБ (`summary::gpu_memory_rows`).
    pub gpu_memory: Option<GpuMemoryReport>,
    /// Паритет стадии-кандидата с эталоном CPU на устройстве (`denoise` 05, G2): только у строк со стадией-кандидатом,
    /// чья фабрика паритет умеет; провал — нарушение строки `stage_parity` (`WorkloadRow::violation`).
    pub stage_parity: Option<StageParityOutcome>,
}
