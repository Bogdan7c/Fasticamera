//! Сводки стадий шумодава (flight-recorder 04, слой `denoise` «Denoise & Motion»): числа, которые проходы слитого
//! шумодава сами насчитывают по зонам кадра и отдают журналу после fence слота.
//!
//! # Стадии (имена в журнале, поля и смысл — шейдерные заголовки `fused_*_summary.glsl`)
//! * `denoise_hot` — поиск горячих пикселей (проход 1b), 9 полей;
//! * `denoise_temporal` — обновление опорной памяти (проход 2), 11 полей; зоны в сетке ЯКОРЯ, выход группы 14×14;
//! * `denoise_readout` — выдача очищенной картинки (проход 3a), 9 полей;
//! * `denoise_spatial` — пространственная чистка (проход 3b), 11 полей (два — «максимум»).
//!
//! # Части
//! * [`fields`] — словарь: стадии, имена и виды полей, единицы, форма групп, защита суммы от переполнения `u32`;
//! * [`frame`] — типы кадра: запрос ([`DenoiseSummaryRequest`], [`RawFrameSummaries`]) и итоги сбора;
//! * [`twins`] — ленивая сборка близнецов и буферов; [`stage_buffers`] — буферы одной стадии;
//! * [`record`] — запись стадии в кадр, сбор после fence, снятие ожидания;
//! * [`raw_frame`] — общие крючки RAW-кадра: один вызов на фазу для сводок уровней и стадий шумодава.
//!
//! # Инварианты
//! * сводка не меняет картинку: близнец — отдельный шейдер, обычные SPIR-V побайтно прежние; включение — выбором
//!   пайплайна на кадре;
//! * слой выключен — близнецы НЕ строятся ([`FusedDenoiser::new`] их не создаёт), кадр `Off` не записывает ни одной
//!   команды сверх обычных;
//! * записывается только то, что кадр действительно запускает: стадия, которую кадр пропустил (CPU-рестарт не запускает
//!   `denoise_temporal`, выключенный слой горячих пикселей — `denoise_hot`, режим `Off` — `denoise_spatial`), даёт
//!   [`DenoiseStageCollect::NotRun`], а не нулевую сводку;
//! * ожидающая сводка слота не переживает кадр без сводки, не отправленный сабмит, сбой записи и повторную запись слота;
//! * сетку, при которой сумма поля могла бы переполнить `u32`, шумодав отвергает ДО записи команд.

mod error;
mod fields;
mod frame;
mod raw_frame;
mod record;
mod stage_buffers;
mod twins;

use gpu_vulkan::shader_summary::SummaryGrid;

pub use self::error::DenoiseSummaryError;
pub use self::fields::{
    DENOISE_HOT_SUMMARY_FIELD_NAMES, DENOISE_READOUT_SUMMARY_FIELD_NAMES, DENOISE_SPATIAL_SUMMARY_FIELD_NAMES,
    DENOISE_TEMPORAL_SUMMARY_FIELD_NAMES, DenoiseSummaryStage, SPATIAL_CHANGE_CAP_SIGMA, SPATIAL_FIXED_POINT_SCALE,
    TEMPORAL_ACCEPTED_D2_CAP, TEMPORAL_ACCEPTED_D2_SCALE,
};
pub use self::frame::{
    DenoiseStageCollect, DenoiseStageInfo, DenoiseSummaryCollect, DenoiseSummaryReadouts, DenoiseSummaryRequest,
    RawFrameSummaries,
};
pub(super) use self::record::{ReadoutOutput, StageDispatch};
use self::twins::DenoiseSummaryTwins;

/// Состояние сводок шумодава: близнецы (строятся по запросу) и решение текущего кадра. Живёт в `FusedDenoiser`;
/// снаружи модуля поля не трогают — только методы шумодава.
#[derive(Default)]
pub(super) struct DenoiseSummaryState {
    /// `None` — близнецы не построены.
    twins: Option<DenoiseSummaryTwins>,
    /// Сетка сводок записываемого сейчас RAW-кадра; `None` — кадр без сводок. Живёт только внутри записи кадра.
    frame_grid: Option<SummaryGrid>,
}

impl DenoiseSummaryState {
    /// Сетка сводок записываемого сейчас кадра.
    pub(super) fn frame_grid(&self) -> Option<SummaryGrid> {
        self.frame_grid
    }
}
