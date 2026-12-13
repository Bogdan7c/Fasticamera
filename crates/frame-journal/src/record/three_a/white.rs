//! Записи слоя `white` (сессия 05, FR38): применённое белое кадра, удерживаемое белое движка, оценка белого от HAL.
//!
//! Кто что пишет:
//! - поток рендера: `white_frame` на каждый кадр обработки;
//! - движок камеры: `white_state` при смене удерживаемого белого и как повтор состояния (FR36);
//! - поток камеры: `white_hint` — оценка баланса белого самой камеры.
//!
//! Связь рендера и движка — поколение указания (`directive_generation` у рендера и `generation` у движка): запись
//! рендера несёт поколение, применённое на кадре, а запись движка — поколение его последней публикации.

use serde::{Deserialize, Serialize};

use super::numbers::{self, array_option};
use super::vocab::TransitionKind;
use crate::record::InlineText;

/// Ёмкость имени источника белого (`phone` и подобные идентификаторы источников).
pub const WHITE_SOURCE_NAME_CAPACITY: usize = 16;

/// Имя источника белого (`phone`): короткая строка фиксированной ёмкости.
pub type WhiteSourceName = InlineText<WHITE_SOURCE_NAME_CAPACITY>;

/// Белая точка на кадре: температура в майредах (обратная к кельвинам), отклонение от кривой чёрного тела и
/// координаты на диаграмме xy.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WhitePointRecord {
    /// Обратная температура, мк⁻¹ (`1e6 / K`).
    #[serde(with = "numbers::number")]
    pub mired: f64,
    /// Отклонение от кривой чёрного тела (`Duv`).
    #[serde(with = "numbers::number")]
    pub duv: f64,
}

/// Белая точка в координатах диаграммы xy.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WhiteChromaticityRecord {
    /// Координата x.
    #[serde(with = "numbers::number")]
    pub x: f64,
    /// Координата y.
    #[serde(with = "numbers::number")]
    pub y: f64,
}

/// Откуда взято применённое белое кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteAppliedFrom {
    /// По указанию движка.
    Directive,
    /// Указания ещё нет: взято запасное белое (D65).
    NoDirective,
}

/// Идёт ли плавный переход к целевому белому на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum WhiteRamp {
    /// Перехода нет: применённое равно целевому.
    None,
    /// Переход идёт.
    Ramping {
        /// Доля пройденного перехода, 0…1.
        #[serde(with = "numbers::number")]
        progress: f32,
    },
}

/// Холодный старт белого: что сделано с кадром, пока источник не ответил.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum WhiteReveal {
    /// Кадр показан.
    Show,
    /// Кадр скрыт до ответа источника.
    Hide,
    /// Предел скрытых кадров исчерпан, кадр показан принудительно.
    ShowForced {
        /// Сколько кадров скрыто до принудительного показа.
        hidden: u32,
    },
}

/// `white_frame`: белое, применённое к кадру обработки. Пишется на каждый кадр обработки.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WhiteFrameRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Применённая белая точка (майреды и Duv); нет — указания движка ещё нет, и применено запасное белое, у которого
    /// есть только координаты xy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<WhitePointRecord>,
    /// Применённое белое на диаграмме xy: есть всегда (по нему считались параметры ISP).
    pub applied_xy: WhiteChromaticityRecord,
    /// Откуда взято применённое.
    pub applied_from: WhiteAppliedFrom,
    /// Цель перехода; нет — указания ещё нет.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<WhitePointRecord>,
    /// Ход перехода.
    pub transition: WhiteRamp,
    /// Поколение указания движка, применённого на кадре.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub directive_generation: Option<u64>,
    /// Номер заявки источнику белого, ожидающей ответа, если она есть.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<u64>,
    /// Холодный старт белого на этом кадре; нет — открытия нет.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_start: Option<WhiteReveal>,
}

/// Почему записано `white_state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteStateCause {
    /// Удерживаемое белое изменилось (ручная правка, ответ источника, возврат в приложение).
    Changed,
    /// Белое сдвинуто слежением.
    Followed,
    /// Изменились режим или скорость слежения.
    FollowChanged,
    /// Изменилось происхождение белого при том же значении (например, источник → ручное).
    OriginChanged,
    /// Повтор состояния на первом событии нового файла журнала (FR36).
    JournalFileStart,
    /// Повтор состояния после включения слоя (FR36).
    LayerEnabled,
}

/// Происхождение удерживаемого белого.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum WhiteOriginRecord {
    /// Белое взято у источника (`phone`).
    Source {
        /// Имя источника.
        source: WhiteSourceName,
    },
    /// Человек задал белое руками.
    Manual,
    /// Запасное белое: никто белое не называл.
    Fallback,
}

/// Удерживаемое белое движка: значение и происхождение.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HeldWhiteRecord {
    /// Температура, К.
    #[serde(with = "numbers::number")]
    pub kelvin: f64,
    /// Отклонение от кривой чёрного тела (`Duv`).
    #[serde(with = "numbers::number")]
    pub duv: f64,
    /// Происхождение.
    pub origin: WhiteOriginRecord,
}

/// Слежение движка за белым («Auto»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum WhiteFollowMode {
    /// Слежения нет.
    Off,
    /// Слежение идёт.
    Following { source: WhiteSourceName },
    /// Слежение держит замок AE/AF.
    HeldByLock { source: WhiteSourceName },
    /// Слежение на паузе.
    Paused { source: WhiteSourceName },
}

/// Правило возобновления белого при возврате в приложение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteResumeRuleRecord {
    /// Взять белое у источника открытия.
    TakeFromSource,
    /// Держать последнее.
    KeepLast,
}

/// `white_state`: что удерживает движок и как ведёт слежение. Пишется при смене и как повтор состояния (FR36).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WhiteStateRecord {
    /// Поколение последней опубликованной директивы; нет — движок ещё ничего не публиковал. Смена происхождения
    /// без смены значения директивы не даёт: тогда поколение прежнее.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// Почему запись.
    pub cause: WhiteStateCause,
    /// Удерживаемое белое.
    pub held: HeldWhiteRecord,
    /// Слежение.
    pub follow: WhiteFollowMode,
    /// Выбранная скорость слежения, мс; нет — выбрана по умолчанию.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow_speed_ms: Option<u32>,
    /// Переход, с которым белое опубликовано; нет — белое не публиковалось.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<TransitionKind>,
    /// Номер заявки источнику, ожидающей ответа.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<u64>,
    /// Правило возобновления.
    pub resume_rule: WhiteResumeRuleRecord,
}

/// `white_hint`: оценка баланса белого, которую сделала камера (HAL) для кадра.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WhiteHintRecord {
    /// Номер кадра камеры.
    pub seq: u64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
    /// Усиления цвета по четырём каналам мозаики; нет — камера не сообщила.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "array_option")]
    pub color_gains: Option<[f32; 4]>,
    /// Нейтральная точка `[R, G, B]`; нет — камера не сообщила.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "array_option")]
    pub neutral_point: Option<[f32; 3]>,
}

/// Запись слоя `white`. Вид записи — внутренний тег `k`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum WhiteRecord {
    WhiteFrame(WhiteFrameRecord),
    WhiteState(WhiteStateRecord),
    WhiteHint(WhiteHintRecord),
}

impl WhiteRecord {
    /// Значение поля `k` (ключ карты `footer.counts`).
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::WhiteFrame(_) => "white_frame",
            Self::WhiteState(_) => "white_state",
            Self::WhiteHint(_) => "white_hint",
        }
    }
}
