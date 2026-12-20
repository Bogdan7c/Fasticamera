//! Закрытые словари слоя `stabilization`: значения перечислений записей.
//!
//! Журнал не знает стабилизатор: продюсер сам переводит свои типы в эти перечисления. Имена значений взяты у их
//! владельцев (`StabilizationMode`, `HorizonBehavior`, `HorizonReference`, `VideoOrientationHint`,
//! `OisCompensationMode`, `LensFacing`) и пишутся в `snake_case` теми же правилами `serde`, что у владельцев.
//! Читаются обратно теми же перечислениями (повтор на ПК): неизвестное значение — ошибка разбора, а не молчание.

use serde::{Deserialize, Serialize};

/// Режим стабилизации (`mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabMode {
    /// Стабилизация выключена: кадр идёт без look-ahead и варпа движения.
    Off,
    Standard,
    Action,
    Horizon,
}

/// Чем кончилась подача кадра в стабилизатор (`stab_input.ingest`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabIngest {
    /// Кадр принят стабилизатором (`push_frame` вызван).
    Pushed,
    /// У кадра нет геометрии камеры: стабилизатору он не подан.
    NoGeometry,
    /// Время кадра негодно: стабилизатору он не подан.
    BadTiming,
}

/// Что подставлено вместо недостающих метаданных времени кадра (`timing.fallback`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TimingFallback {
    /// Всё взято из паспорта кадра.
    None,
    /// Выдержка взята не из паспорта кадра (из памяти потока или умолчание).
    Exposure,
    /// Перекос затвора взят не из паспорта кадра.
    ReadoutSkew,
    /// Обе величины взяты не из паспорта кадра.
    ExposureAndReadoutSkew,
}

/// Откуда взята геометрия камеры (`geometry.source`, sim-04d).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabGeometrySource {
    /// Из профиля устройства: фокус, оптическая ось, оси гироскопа и сдвиг часов измерены.
    Profile,
    /// Придумана: профиля нет или он не знает эту камеру. Фокус взят долей ширины кадра, сдвиг часов — ноль, поэтому
    /// поправка стабилизатора может быть заметно неверной.
    Assumed,
}

/// Оптическая стабилизация объектива с точки зрения геометрии камеры (`geometry.ois`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OisGeometry {
    /// Объектив без OIS или он выключен.
    Absent,
    /// OIS работает, но его отсчёты не отданы (телефон их не отдаёт).
    ActiveUnreported,
}

/// Куда смотрит камера (`lens_facing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabLensFacing {
    Back,
    Front,
    External,
}

/// Режим OIS из ответа камеры (`camera.ois_mode`).
///
/// В JSON: `"off"`, `"on"` или `{"other":N}` для кода, которого этот словарь не знает (вендорский режим): код
/// сохраняется как есть, чтобы факт не терялся.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraOisMode {
    Off,
    On,
    /// Неизвестный словарю код режима.
    Other(u8),
}

/// Покрыло ли гироскопом окно кадра (`push.coverage`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GyroCoverage {
    Ok,
    /// В окне нет ни одного отсчёта.
    NoSamples,
    /// В окне дыра больше допустимой.
    Gap,
    /// В окне есть нечисловой отсчёт.
    NonFinite,
}

/// Что стало с показанием гравитации при подаче кадра (`push.gravity_gate`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GravityGate {
    /// Показание принято.
    Used,
    /// Показание устарело.
    Stale,
    /// Модуль вектора негоден.
    BadMagnitude,
    /// Показания нет, а оно нужно.
    Absent,
    /// Показание этому кадру не нужно (горизонт не удерживается).
    NotNeeded,
}

/// Итог выходного кадра (`stab_frame.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabOutcome {
    Ready,
    Passthrough,
    Degraded,
}

/// Причина деградации кадра (`stab_frame.reason`); только при `outcome: degraded`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabDegradedReason {
    NoSamples,
    Gap,
    NonFinite,
}

/// Откуда взята сетка варпа выходного кадра (`stab_frame.grid_source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabGridSource {
    /// Сетка решена ограничителем границ сенсора: поправка проверена на «0 чёрных пикселей».
    Solved,
    /// Запасная тождественная сетка: даже при нулевой поправке сетка выходила за сенсор, поворот не применён.
    FallbackIdentity,
    /// Сетка построена без решения ограничителем: кадр режима `Off` (`passthrough`) или кадр с дырой в гироскопе
    /// (`degraded`).
    Unsolved,
}

/// Удержание горизонта (`horizon.behavior`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabHorizonBehavior {
    Disabled,
    Leveling,
    Full360Lock,
}

/// Опора удержания горизонта (`horizon.reference`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabHorizonReference {
    Gravity,
    Unavailable,
}

/// Ориентация видео (`stab_control.orientation`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabOrientation {
    Landscape0,
    Portrait90,
    ReverseLandscape180,
    ReversePortrait270,
}

/// Что случилось со стабилизатором (`stab_control.op`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabControlOp {
    OrientationLive,
    OrientationFreeze,
    OrientationRelease,
    Reset,
    Flush,
    /// Кольцо гироскопа заменено другим.
    RingSwapped,
    /// Стабилизатор сброшен (экземпляр отброшен).
    Dropped,
}

/// Почему записана конфигурация (`stab_config.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StabConfigReason {
    /// Стабилизатор создан.
    Created,
    /// Началась запись видео: конфигурация повторена, чтобы её было видно в самом журнале записи.
    RecordingStart,
    /// Началась RAW-сцена: долгая память стабилизатора сброшена, конфигурация повторена. Без неё журнал сцены не
    /// годится для повтора стабилизатора на ПК: создание уходит в предысторию или раньше неё.
    SceneStart,
}
