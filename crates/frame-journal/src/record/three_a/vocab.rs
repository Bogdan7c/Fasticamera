//! Общий словарь записей слоёв `exposure`, `white`, `focus` и действий/событий основы про 3A.
//!
//! Закрытые перечни значений, которыми пользуются несколько видов записей. Продюсер переводит свои типы в эти
//! перечни у себя (crate журнала — лист графа и домен не знает). Все типы — `Copy`, без кучи, и умеют читаться
//! обратно (`Deserialize`), кроме тех, где это явно сказано.

use serde::{Deserialize, Serialize};

/// Замок экспозиции и фокуса (AE/AF lock) на момент записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LockState {
    /// Замка нет: автоматика свободна.
    Unlocked,
    /// Замок стоит: автоматика держит достигнутое.
    Locked,
}

/// Защита от мерцания ламп, выбранная человеком (`flicker`, не путать с показанием HAL — [`SceneFlickerReading`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlickerProtectionMode {
    /// Защиты нет.
    #[serde(rename = "off")]
    Off,
    /// Выдержка кратна полупериоду сети 50 Гц.
    #[serde(rename = "50hz")]
    Mains50Hz,
    /// Выдержка кратна полупериоду сети 60 Гц.
    #[serde(rename = "60hz")]
    Mains60Hz,
}

/// Режим фонарика видео (`action: torch`): выбранный человеком, как его принял движок (`VideoTorchMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TorchModeRecord {
    /// Фонарик выключен.
    Off,
    /// Фонарик горит постоянно.
    On,
    /// Фонарик решает сам при старте записи (по темноте сцены).
    Auto,
}

/// Показание детектора мерцания HAL на кадре (`scene_flicker`). На решения не влияет, пишется для диагностики.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SceneFlickerReading {
    /// HAL не видит мерцания.
    #[serde(rename = "none")]
    None,
    /// HAL видит мерцание сети 50 Гц.
    #[serde(rename = "50hz")]
    Mains50Hz,
    /// HAL видит мерцание сети 60 Гц.
    #[serde(rename = "60hz")]
    Mains60Hz,
}

/// Кто ведёт параметр: автомат или человек (зеркало `Control<T>` домена). Пишется как `{"mode":"auto"}` или
/// `{"mode":"manual","value":400}`: «авто» и «ноль вручную» различаются.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode", content = "value")]
pub enum ManualValue<T> {
    /// Ведёт автомат.
    Auto,
    /// Человек задал значение.
    Manual(T),
}

/// Для чего поток камеры: определяет шаблон запроса (зеркало `CaptureIntent`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamIntent {
    /// Видоискатель.
    Preview,
    /// Запись видео.
    VideoRecord,
}

/// Откуда пришёл результат кадра: какой запрос его породил (зеркало `RequestOrigin` без вложенных номеров;
/// номер запроса фокусировки несёт `focus_frame.trigger_request`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultOrigin {
    /// Повторяющийся запрос потока.
    Repeating,
    /// Разовый запрос триггера фокуса.
    FocusTrigger,
    /// Кадр серии.
    Burst,
    /// Снимок со вспышкой.
    FlashStill,
    /// Контекст запроса не найден (незнакомый ключ).
    Unknown,
}

/// Состояние автоэкспозиции HAL на кадре (`ae_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeStateReading {
    Inactive,
    Searching,
    Converged,
    Locked,
    FlashRequired,
    Precapture,
}

/// Состояние автофокуса HAL на кадре (`af_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfStateReading {
    Inactive,
    PassiveScan,
    PassiveFocused,
    PassiveUnfocused,
    ActiveScan,
    FocusedLocked,
    NotFocusedLocked,
}

/// Состояние линзы на кадре (`lens_state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensStateReading {
    Stationary,
    Moving,
}

/// Исход фокусировки по тапу (зеркало `FocusOutcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusOutcomeKind {
    /// Сфокусировано.
    Focused,
    /// Камера не нашла фокус.
    NotFocused,
    /// Срок ожидания вышел.
    TimedOut,
    /// Триггер до камеры не дошёл.
    TriggerNotDelivered,
}

/// Исход фокусировки, который считается сбоем и пишется событием `focus_failed` (удачный исход в события не идёт).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusFailure {
    /// Камера не нашла фокус.
    NotFocused,
    /// Срок ожидания вышел.
    TimedOut,
    /// Триггер до камеры не дошёл.
    TriggerNotDelivered,
}

/// Почему команда движка отклонена как неуместная в текущем состоянии (зеркало `InvalidStateReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandRefusal {
    NoCameraRequested,
    NoStreamModeRequested,
    EngineFailed,
    NotStreaming,
    BracketInProgress,
    FlashInProgress,
    RearLensLockedDuringRecording,
    /// `RestartStream`: камера закрыта, пересобирать нечего (зеркало `NothingToRestart`).
    NothingToRestart,
    /// `RestartStream` во время записи: пересборка оборвала бы кадры файла или сцены (зеркало
    /// `RestartForbiddenDuringRecording`).
    RestartForbiddenDuringRecording,
}

/// Переход к новому белому (зеркало `WhiteTransition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum TransitionKind {
    /// Скачком.
    Immediate,
    /// Плавно за указанное время.
    Over { duration_ms: u32 },
}

/// Идёт ли слежение белого за сценой или стоит на паузе (команда `SetWhiteFollowPause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowPause {
    /// Слежение идёт.
    Running,
    /// Слежение на паузе.
    Paused,
}

/// Какая ось белого поправлена (зеркало `WhiteAdjustment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhiteAxis {
    /// Температура, К.
    Temperature,
    /// Оттенок (`Duv`).
    Tint,
}

/// Нормированный прямоугольник `[x, y, ширина, высота]` в долях кадра (0…1). В записях пишется по правилу
/// «не число → `null`» (модуль `scalar` слоя `stabilization`), поэтому поле объявляется с
/// `#[serde(serialize_with = "crate::record::three_a::numbers::array::serialize")]` (в действиях основы) или
/// `with = "array_option"` (в записях слоёв).
pub type NormalizedRect = [f32; 4];
