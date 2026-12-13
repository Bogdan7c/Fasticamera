//! Типы кадра для сводок шумодава: запрос (что кадр делает со сводками) и итоги сбора (что вернулось по каждой стадии).

use gpu_vulkan::shader_summary::{SummaryGrid, SummaryReadout, SummaryZoneMap};
use isp_vulkan::viewfinder::front_pass::summary::FrontSummary;

use super::fields::DenoiseSummaryStage;

/// Что кадр делает со сводками стадий шумодава. Явный выбор вместо `bool`/`Option`: `Off` — ровно прежний путь и
/// прежние пайплайны, ни одной команды сверх обычных.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DenoiseSummaryRequest {
    /// Сводок нет: обычные пайплайны; несобранный результат прошлого кадра слота сбрасывается.
    #[default]
    Off,
    /// Сводки всех стадий, которые кадр запустит, с сеткой зон `grid` (урезается до числа рабочих групп стадии).
    Collect(SummaryGrid),
}

/// Все сводки, которые запрашивает один RAW-кадр шумодава: уровни первого прохода (`front_levels`) и стадии слоя
/// `denoise`. Раздельные поля: слои журнала включаются независимо.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawFrameSummaries {
    /// Сводка уровней первого прохода (слой `processing_zoom`).
    pub levels: FrontSummary,
    /// Сводки стадий шумодава (слой `denoise`).
    pub denoise: DenoiseSummaryRequest,
}

impl RawFrameSummaries {
    /// Никаких сводок: прежний путь кадра.
    pub const NONE: Self = Self {
        levels: FrontSummary::Off,
        denoise: DenoiseSummaryRequest::Off,
    };

    /// Только сводка уровней (слой `processing_zoom`), стадий шумодава нет.
    pub const fn levels_only(levels: FrontSummary) -> Self {
        Self {
            levels,
            denoise: DenoiseSummaryRequest::Off,
        }
    }

    /// Только сводки стадий шумодава (слой `denoise`) с сеткой `grid`, сводки уровней нет.
    pub const fn denoise_only(grid: SummaryGrid) -> Self {
        Self {
            levels: FrontSummary::Off,
            denoise: DenoiseSummaryRequest::Collect(grid),
        }
    }
}

/// Собранная сводка одной стадии: карта зон (по ней читать слова из [`SummaryReadout`]) и вариант шейдера.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenoiseStageInfo {
    /// Карта зон: сетка (эффективная, может быть меньше заказанной), форма dispatch, размер выхода.
    pub zone_map: SummaryZoneMap,
    /// Вариант шейдера, которым записан кадр (имя уходит в `variant` записи журнала): `f32`/`f16` у `denoise_hot`;
    /// `nearest`/`bilinear`/`catmull_rom` у `denoise_temporal` и `denoise_readout`; `bilateral_5x5`/`bilateral_3x3`/
    /// `chroma_half_5x5`/`chroma_half_3x3` у `denoise_spatial`.
    pub variant: &'static str,
}

/// Итог сбора одной стадии. Различие важно читателю журнала: «стадия не работала» — не нулевая сводка.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DenoiseStageCollect {
    /// Сводка прочитана в приёмник стадии.
    Ready(DenoiseStageInfo),
    /// Нечего собирать: стадия на кадре не запускалась (CPU-рестарт не запускает `denoise_temporal`; слой горячих
    /// пикселей выключен — нет `denoise_hot`; пространственный режим `Off` — нет `denoise_spatial`), сводку не
    /// просили, она уже собрана или отброшена откатом. Приёмник стадии НЕ тронут.
    NotRun,
}

/// Итог [`FusedDenoiser::collect_denoise_summaries`](crate::FusedDenoiser::collect_denoise_summaries) по стадиям.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DenoiseSummaryCollect {
    /// `denoise_hot`.
    pub hot: DenoiseStageCollect,
    /// `denoise_temporal`.
    pub temporal: DenoiseStageCollect,
    /// `denoise_readout`.
    pub readout: DenoiseStageCollect,
    /// `denoise_spatial`.
    pub spatial: DenoiseStageCollect,
}

impl DenoiseSummaryCollect {
    /// Итог нужной стадии.
    pub const fn stage(&self, stage: DenoiseSummaryStage) -> DenoiseStageCollect {
        match stage {
            DenoiseSummaryStage::Hot => self.hot,
            DenoiseSummaryStage::Temporal => self.temporal,
            DenoiseSummaryStage::Readout => self.readout,
            DenoiseSummaryStage::Spatial => self.spatial,
        }
    }
}

/// Приёмники чтения по стадиям: выделяются ОДИН раз читателем, каждое чтение копирует слова без выделения памяти
/// (на горячем пути рендера кадровая аллокация запрещена).
#[derive(Debug, Clone, Default)]
pub struct DenoiseSummaryReadouts {
    hot: SummaryReadout,
    temporal: SummaryReadout,
    readout: SummaryReadout,
    spatial: SummaryReadout,
}

impl DenoiseSummaryReadouts {
    /// Выделяет четыре приёмника (единственное выделение за жизнь набора).
    pub fn new() -> Self {
        Self::default()
    }

    /// Приёмник стадии: слова последнего успешного чтения.
    pub const fn stage(&self, stage: DenoiseSummaryStage) -> &SummaryReadout {
        match stage {
            DenoiseSummaryStage::Hot => &self.hot,
            DenoiseSummaryStage::Temporal => &self.temporal,
            DenoiseSummaryStage::Readout => &self.readout,
            DenoiseSummaryStage::Spatial => &self.spatial,
        }
    }

    pub(super) const fn stage_mut(&mut self, stage: DenoiseSummaryStage) -> &mut SummaryReadout {
        match stage {
            DenoiseSummaryStage::Hot => &mut self.hot,
            DenoiseSummaryStage::Temporal => &mut self.temporal,
            DenoiseSummaryStage::Readout => &mut self.readout,
            DenoiseSummaryStage::Spatial => &mut self.spatial,
        }
    }
}
