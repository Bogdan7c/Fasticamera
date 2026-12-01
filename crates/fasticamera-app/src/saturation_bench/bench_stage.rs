//! Стадии-кандидаты для строк стенда насыщения (план `denoise`, сессия 05, пакет G1): имя стадии в каталоге и
//! фабрика, которая по имени создаёт стадию.
//!
//! # Зачем фабрика, а не перечисление в каталоге
//! Каталог — данные без GPU: строка называет стадию по имени ([`BenchStageId`]). Создаёт её исполнитель через
//! [`BenchStageFactory`] ДО окна замера (все пайплайны и буферы — в конструкторе стадии). Кандидаты шумодава живут в
//! своём GPU-crate (`denoise-vulkan`), и регистрирует их там, где собирается исполнитель (пакет G2); тесты ПК подают
//! свою фабрику с учебной стадией. Без фабрики ([`NoCandidateStages`]) строка со стадией — честный провал сборки с
//! причиной, а не тихая строка без стадии.

use ash::vk;
use gpu_vulkan::context::GpuContext;
use isp_vulkan::saturation::BenchMosaicStage;
use serde::Serialize;

use super::stage_parity::{StageParityOutcome, StageParityRequest};

/// Имя стадии-кандидата в каталоге (то же, что знает фабрика).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct BenchStageId(pub &'static str);

/// Есть ли у строки стадия над плоскостью.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "stage", rename_all = "snake_case")]
pub enum StageChoice {
    /// Стадии нет (налог разреза: передний проход + видоискатель из плоскости).
    NoStage,
    /// Стадии нет, но кадры и отпечаток — как у строки-кандидата (та же серия со сдвигом и шумом, тот же сброс и K
    /// кадров): эталон пары «кандидат → без стадии». Эталон на одном повторяющемся кадре сравнивал бы разные кадры.
    NoStageOnSequence,
    /// Стадия-кандидат по имени.
    Candidate {
        /// Имя для фабрики.
        id: BenchStageId,
    },
    /// Стадия-опыт абляции по имени: кадры и отпечаток — как у кандидата, но паритета с эталоном у строки НЕТ по
    /// замыслу (опыт меняет ответ или ход кадров ради цены, `denoise` 05, пакет H). Строка меряет только цену.
    CostOnly {
        /// Имя для фабрики.
        id: BenchStageId,
    },
}

/// Что нужно стадии, чтобы создать свои объекты GPU (как `lab_stages::StageGpuSetup`).
#[derive(Debug, Clone, Copy)]
pub struct BenchStageSetup<'a> {
    /// Контекст GPU исполнителя.
    pub context: &'a GpuContext,
    /// Размер плоскости мозаики (полезная область кадра работы: 4096×3072 у видоискателя, 4096×2304 у V4).
    pub extent: vk::Extent2D,
    /// Слотов кадра у работы.
    pub frame_slots: usize,
}

/// Почему стадию не создали.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BenchStageError {
    /// Фабрика такой стадии не знает.
    #[error("стадия стенда {id:?} не зарегистрирована в фабрике исполнителя")]
    Unknown {
        /// Имя из каталога.
        id: &'static str,
    },
    /// Стадия известна, но её объекты не созданы.
    #[error("стадия стенда {id:?} не создана: {reason}")]
    CreateFailed {
        /// Имя из каталога.
        id: &'static str,
        /// Причина текстом (ошибка GPU или конфигурации стадии).
        reason: String,
    },
}

/// Фабрика стадий-кандидатов исполнителя.
pub trait BenchStageFactory {
    /// Создаёт стадию `id` целиком (вне окна замера).
    fn create(
        &self,
        id: BenchStageId,
        setup: &BenchStageSetup<'_>,
    ) -> Result<Box<dyn BenchMosaicStage>, BenchStageError>;

    /// Паритет стадии `id` с её эталоном CPU на ЭТОМ устройстве (после прогона строки, вне окна замера; см.
    /// `stage_parity`). `None` — фабрика паритета не умеет (учебные стадии тестов): строке нечего добавить.
    fn device_parity(&self, id: BenchStageId, request: &StageParityRequest<'_>) -> Option<StageParityOutcome> {
        let _ = (id, request);
        None
    }
}

/// Фабрика без стадий (умолчание исполнителя, пока кандидаты не зарегистрированы).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoCandidateStages;

impl BenchStageFactory for NoCandidateStages {
    fn create(
        &self,
        id: BenchStageId,
        _setup: &BenchStageSetup<'_>,
    ) -> Result<Box<dyn BenchMosaicStage>, BenchStageError> {
        Err(BenchStageError::Unknown { id: id.0 })
    }
}
