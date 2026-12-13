//! Закрытые словари слоя `processing_zoom`, добавленные сессией 04: параметры обработки, план зума, смена потока.

use serde::Serialize;
use serde::ser::{SerializeSeq, Serializer};

/// Какой вход параметров ISP изменился (`processing_params.changed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ParamChange {
    /// Поток (паспорт сенсора) другой.
    Stream,
    /// Белая точка.
    White,
    /// Уровни чёрного и белого.
    Levels,
    /// Рабочее цветовое пространство экрана.
    Gamut,
    /// Профиль выхода.
    OutputProfile,
    /// Подтяжка экспозиции нашим AE.
    ExposureGain,
    /// Вид картинки (look).
    Look,
    /// Базовая кривая тона.
    ToneBase,
    /// Карта затенения объектива.
    LensShading,
    /// Набор стадий ISP, применённый к обработке кадров потока (`processing_params.stages`). Сам набор параметров не
    /// меняет: запись с одним этим именем пишется на первом кадре с новым набором, когда параметры не пересчитывались.
    Stages,
}

impl ParamChange {
    /// Все значения в порядке записи в строку журнала.
    pub const ALL: [ParamChange; 10] = [
        ParamChange::Stream,
        ParamChange::White,
        ParamChange::Levels,
        ParamChange::Gamut,
        ParamChange::OutputProfile,
        ParamChange::ExposureGain,
        ParamChange::Look,
        ParamChange::ToneBase,
        ParamChange::LensShading,
        ParamChange::Stages,
    ];

    /// Бит значения в [`ParamChangeSet`]: порядок ряда `ALL`.
    const fn bit(self) -> u16 {
        1 << (self as u16)
    }
}

/// Набор изменившихся входов параметров. Без кучи (`Copy`, два байта); в строку пишется массивом имён в порядке
/// [`ParamChange::ALL`], пустой набор — `[]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ParamChangeSet(u16);

impl ParamChangeSet {
    /// Пустой набор.
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Набор с добавленным входом.
    pub const fn with(self, change: ParamChange) -> Self {
        Self(self.0 | change.bit())
    }

    /// Есть ли вход в наборе.
    pub const fn contains(self, change: ParamChange) -> bool {
        self.0 & change.bit() != 0
    }

    /// Пуст ли набор.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Входы набора в порядке [`ParamChange::ALL`].
    pub fn iter(self) -> impl Iterator<Item = ParamChange> {
        ParamChange::ALL
            .into_iter()
            .filter(move |change| self.contains(*change))
    }
}

impl FromIterator<ParamChange> for ParamChangeSet {
    fn from_iter<T: IntoIterator<Item = ParamChange>>(iter: T) -> Self {
        iter.into_iter().fold(Self::empty(), Self::with)
    }
}

impl Serialize for ParamChangeSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(None)?;
        for change in self.iter() {
            sequence.serialize_element(&change)?;
        }
        sequence.end()
    }
}

/// Почему написана запись `processing_params` (`processing_params.cause`). Явна у каждой записи: читатель журнала не
/// выводит причину из `changed`.
///
/// Полные значения параметров несут записи ВСЕХ причин; различаются они тем, что стало поводом записать. Только
/// `resolved` — настоящий пересчёт параметров (счётчик `params_resolved` камеры); остальные причины — повтор или смена
/// набора стадий без пересчёта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingParamsCause {
    /// Параметры ISP пересчитаны; `changed` перечисляет, какие входы изменились (на том же кадре мог сменить и набор
    /// стадий — тогда в `changed` есть и `stages`).
    Resolved,
    /// Параметры не пересчитывались, сменился применённый набор стадий; `changed == [stages]`.
    StagesChanged,
    /// Повтор текущего состояния на первом обработанном кадре нового файла журнала: файл начинается с предыстории в две
    /// секунды, и без повтора в нём не было бы сказано, какая обработка действует; `changed == []`.
    JournalFileStart,
    /// Повтор текущего состояния на первом кадре после включения слоя `processing_zoom` при работающей камере
    /// (слой включили в настройках); `changed == []`.
    LayerEnabled,
}

/// Вид плана зума видео (`zoom_plan.kind`, `zoom_plan_changed.from/to`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomPlanKind {
    /// Широкий: читается весь охват сенсора.
    Wide,
    /// Чёткий: читается меньший участок сенсора.
    Sharp,
}

/// Откуда взят план зума (`zoom_plan.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomPlanSource {
    /// Из книги приёма кадров.
    IngestBook,
    /// От соседнего кадра.
    Neighbour,
    /// Умолчание цепочки.
    ChainDefault,
}

/// Как план читает сенсор (`zoom_plan.sampling`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoomSampling {
    /// Один к одному, без усреднения.
    Native,
    /// Усреднение по площади (коробочный фильтр).
    AreaBox,
}

/// Что запустило новое поколение потока (`stream_change.cause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamChangeCause {
    /// Пришёл кадр с новым паспортом потока.
    NewPassport,
    /// Поток стал неактивным.
    StreamInactive,
}

/// Почему параметры ISP кадра не посчитаны (`processing_params_failed.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingParamsFailure {
    /// В потоке ещё не было кадра с метаданными.
    NoMetadataYet,
    /// Паспорт потока не описывает сенсор.
    Sensor,
    /// Белая точка не переводится в нейтраль камеры.
    InvalidNeutral,
    /// Уровни кадра не имеют смысла.
    Levels,
    /// Расчёт параметров отказал.
    Resolve,
}

/// Что стало с кадром после отказа параметров (`processing_params_failed.effect`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessingParamsEffect {
    /// Взяты прежние параметры потока: кадр обработан.
    ReusedPrevious,
    /// Параметров нет вовсе: кадр не показан.
    FrameDropped,
}
