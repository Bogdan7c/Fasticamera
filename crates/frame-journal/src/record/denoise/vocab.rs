//! Закрытые словари слоя `denoise`: значения перечислений записей и событий шумодава.
//!
//! Журнал не знает шумодав: продюсер (render-loop) сам переводит свои типы (`DenoiseContext`, `RestartReason`,
//! `MemoryResetCause`, …) в эти перечисления. Имена значений пишутся в `snake_case`; там, где `snake_case` автоматика
//! `serde` испортила бы метку (цифры внутри имени), метка задана явно.

use serde::Serialize;

/// Состояние автомата политики видоискателя (`policy.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoisePolicyState {
    /// Шумодав работает в обычном активном режиме.
    Active,
    /// Дневной bypass: авто-политика увела шумодав на свету.
    DaylightBypass,
    /// Временный bypass на время быстрой серии фото.
    BurstBypass,
    /// Владелец явно выключил шумодав.
    ManualOff,
}

/// Контекст конвейера, для которого выбраны активные слои шумодава (`policy.context`).
///
/// Расхождение с брифом: бриф перечисляет четыре значения (`viewfinder|video_1080p|video_4k30|video_4k60`), а
/// продюсер знает ещё два контекста съёмки фото (`still_single`, `still_burst`) — словарь закрыт по составу
/// продюсера, поэтому они здесь тоже есть.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DenoiseContext {
    /// Живое превью видоискателя.
    #[serde(rename = "viewfinder")]
    Viewfinder,
    /// Одиночный снимок.
    #[serde(rename = "still_single")]
    StillSingle,
    /// Быстрая серия снимков.
    #[serde(rename = "still_burst")]
    StillBurst,
    /// Видеозапись 1080p.
    #[serde(rename = "video_1080p")]
    Video1080p,
    /// Видеозапись 4K30.
    #[serde(rename = "video_4k30")]
    Video4k30,
    /// Видеозапись 4K60.
    #[serde(rename = "video_4k60")]
    Video4k60,
}

/// Сила шумодава, выбранная владельцем (`policy.strength`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseStrength {
    Light,
    Standard,
    Strong,
}

/// Режим пространственного слоя (`policy.layers.spatial`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DenoiseSpatialMode {
    /// Пространственный слой выключен.
    #[serde(rename = "off")]
    Off,
    /// Двусторонний фильтр 5×5.
    #[serde(rename = "bilateral5x5")]
    Bilateral5x5,
    /// Двусторонний фильтр 3×3.
    #[serde(rename = "bilateral3x3")]
    Bilateral3x3,
    /// Только цвет, половинное разрешение.
    #[serde(rename = "chroma_half")]
    ChromaHalf,
    /// Только цвет, половинное разрешение, окно 3×3 (продуктовый режим 1080p60).
    #[serde(rename = "chroma_half3x3")]
    ChromaHalf3x3,
}

/// Чем кончился шаг шумодава по кадру (`denoise_frame.outcome`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseOutcome {
    /// Кадр сложен с памятью.
    Folded,
    /// Память начата заново с этого кадра.
    Restarted,
    /// Временной слой отказался записывать кадр (`refusal`).
    Refused,
    /// Исполнитель не смог выполнить решение.
    Failed,
    /// Шумодав в bypass: временной слой кадр не трогал.
    Bypassed,
    /// Решения по кадру ещё нет (первый шаг цепочки).
    NoFrameYet,
}

/// Почему память шумодава начата заново (`restart.reason`, событие `denoise_reset.reason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseRestartReason {
    /// Первый кадр памяти.
    FirstFrame,
    /// Сброс по внешней просьбе (причина — в `cause`).
    Requested,
    /// Поток сменился.
    StreamChanged,
    /// Номер кадра не после памяти.
    OutOfOrder,
    /// Модели шума нет (причина — в `no_model`).
    NoNoiseModel,
    /// Камера не сообщила выдержку.
    ExposureUnreported,
    /// Модуль движения не дал ответа (причина — в `motion`).
    MotionUnavailable,
    /// Модуль движения ответил с ожидаемой ошибкой выше допуска.
    MotionUnreliable,
}

/// Причина внешнего сброса памяти шумодава (`restart.cause`, `denoise_reset.cause`).
///
/// Первые девять значений — `MemoryResetCause` продюсера; `recreated_*` — журнальные: память сбросило пересоздание
/// самого шумодава (оно не просит сброс, а рождает пустую память); `scene_start` — граница начала сцены (E99), её
/// соответствие в `denoise-model` добавляет владелец обработки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseResetCause {
    Seek,
    Reenabled,
    LensChanged,
    ModeChanged,
    StreamRestarted,
    ReturnedFromBackground,
    SurfaceLost,
    ProcessingFailed,
    Explicit,
    /// Шумодав пересоздан под новый размер кадра.
    RecreatedNewExtent,
    /// Шумодав пересоздан после снятия видеопамяти.
    RecreatedAfterVramRelease,
    /// Граница начала сцены (E98, E99): память сброшена перед первым кадром сцены.
    SceneStart,
}

/// Почему у кадра нет опорного кадра для совмещения (`restart.anchor_missing`): факт, который знает только журнал.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseAnchorMissing {
    /// GPU решил «сброс» на прошлом кадре и опора снята.
    GpuFallbackReset,
    /// Опора перестраивается.
    AnchorRebuild,
    /// Модель шума ещё не готова.
    NoiseNotReady,
    /// Нет базы гироскопа.
    NoGyroBase,
}

/// Как кадр совмещён при сложении (`fold.alignment`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseFoldAlignment {
    /// Движения нет: кадры считаются неподвижными.
    AssumedStatic,
    /// Совмещение по ответу модуля движения.
    Motion,
}

/// Какой режим GPU запланирован по взгляду CPU ДО возможной правки GPU (`planned_gpu_mode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoisePlannedGpuMode {
    Fold,
    Restart,
    Rebase,
}

/// Откуда взята модель шума (`noise.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseNoiseSource {
    /// Таблица устройства.
    DeviceTable,
    /// Профиль телефона из метаданных кадра.
    PhoneProfile,
    /// Модели нет.
    Unavailable,
}

/// Итог встроенного совмещения по результату GPU (`denoise_align.status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseAlignStatus {
    /// Решение по картинке принято.
    AppliedImageFit,
    /// Картинке не поверили, взят гироскоп.
    FallbackGyro,
    /// Не поверили и гироскопу: память сброшена.
    FallbackReset,
}

/// Модель преобразования кадра в опорный (`denoise_align.model`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseAlignModel {
    None,
    Affine,
    Perspective,
    Translation,
}

/// Состояние одной плитки совмещения (`denoise_align.tiles[].status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DenoiseTileStatus {
    Converged,
    NotConverged,
    Degenerate,
    Diverged,
    LeftTheFrame,
    NoTextureTarget,
    NoTextureReference,
}
