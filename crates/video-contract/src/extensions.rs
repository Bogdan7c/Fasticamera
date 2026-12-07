//! Обязательные архитектурные заделы `VA1`–`VA6` (см. `user/video/README.md`).
//!
//! Задел `VA7` (контейнер `FragmentedMp4` и `SegmentPolicy`) живёт в модуле `storage`.
//! Эти типы не реализуют отложенные фичи в плане `video`, но фиксируют стабильные
//! контракты на границах крейтов, чтобы будущие модули подключались без переделки словарей.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::dual_cam::NormalizedCoord;

/// Максимальная длина идентификатора внешней стадии (`VA2`).
pub const MAX_STAGE_ID_LEN: usize = 64;

/// Минимальный порог зебры, IRE (`VA6`).
pub const MIN_ZEBRA_IRE: u8 = 70;
/// Максимальный порог зебры, IRE (`VA6`).
pub const MAX_ZEBRA_IRE: u8 = 105;

/// Минимальный уровень сигнала для снимка аудиометра, дБFS (`VA5`).
pub const MIN_AUDIO_DBFS: f32 = -144.0;

// ============================================================================
// VA1: Multi-exposure HDR видео
// ============================================================================

/// Роль кадра в группе мультиэкспозиционного видео HDR (`VA1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureGroupRole {
    /// Одиночный кадр (текущий конвейер плана `video`) — умолчание.
    #[default]
    Single,
    /// Короткая экспозиция в HDR-склейке (сохранение светов).
    MultiExposureShort,
    /// Длинная экспозиция в HDR-склейке (проработка теней).
    MultiExposureLong,
}

/// Ошибка создания [`LinearHeadroomStops`].
#[derive(Debug, Clone, Copy, PartialEq, Error)]
#[error("запас линейного диапазона должен быть конечным и в 0.0..=8.0 ступенях, получено {stops}")]
pub struct LinearHeadroomError {
    /// Отклонённое значение.
    pub stops: f32,
}

/// Запас линейного рабочего пространства выше `1.0` до кривой тона, в ступенях (`0.0..=8.0`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct LinearHeadroomStops(f32);

impl LinearHeadroomStops {
    /// Создаёт проверенный запас в ступенях.
    pub fn try_new(stops: f32) -> Result<Self, LinearHeadroomError> {
        if stops.is_finite() && (0.0..=8.0).contains(&stops) {
            let normalized = if stops == 0.0 { 0.0 } else { stops };
            Ok(Self(normalized))
        } else {
            Err(LinearHeadroomError { stops })
        }
    }

    /// Возвращает число ступеней запаса.
    pub const fn stops(self) -> f32 {
        self.0
    }
}

impl Default for LinearHeadroomStops {
    fn default() -> Self {
        Self(0.0)
    }
}

impl TryFrom<f32> for LinearHeadroomStops {
    type Error = LinearHeadroomError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<LinearHeadroomStops> for f32 {
    fn from(value: LinearHeadroomStops) -> Self {
        value.0
    }
}

/// Подсказка о динамическом диапазоне линейного кадра (`VA1`).
///
/// Гарантирует, что линейный ISP не клиппирует `> 1.0` до кривой тона даже в одиночных кадрах.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LinearDynamicRangeHint {
    /// Сохраняются ли значения `> 1.0` в линейном пространстве до кривой тона.
    pub preserve_above_one: bool,
    /// Ожидаемый запас светов выше `1.0` (0.0 для обычного кадра, >0 при слиянии).
    pub headroom_stops: LinearHeadroomStops,
}

impl Default for LinearDynamicRangeHint {
    fn default() -> Self {
        Self {
            preserve_above_one: true,
            headroom_stops: LinearHeadroomStops::default(),
        }
    }
}

/// Паспорт метаданных видеокадра (расширяется в будущих сессиях, включает задел `VA1`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoFrameMetadataPassport {
    /// Идентификатор группы экспозиции (одинаковый у `Short` и `Long` одной склейки).
    pub exposure_group_id: u64,
    /// Роль кадра в группе.
    pub exposure_role: ExposureGroupRole,
    /// Подсказка о линейном динамическом диапазоне до тоновой кривой.
    pub dynamic_range: LinearDynamicRangeHint,
}

impl Default for VideoFrameMetadataPassport {
    fn default() -> Self {
        Self {
            exposure_group_id: 0,
            exposure_role: ExposureGroupRole::Single,
            dynamic_range: LinearDynamicRangeHint::default(),
        }
    }
}

// ============================================================================
// VA2: Внешние ускоряемые стадии (Hexagon DSP / HTP / нейросети)
// ============================================================================

/// Ошибка создания [`StageId`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StageIdError {
    /// Пустой идентификатор.
    #[error("идентификатор внешней стадии не должен быть пустым")]
    Empty,
    /// Слишком длинный идентификатор.
    #[error("длина идентификатора стадии ({len}) превышает {MAX_STAGE_ID_LEN}")]
    TooLong {
        /// Фактическая длина.
        len: usize,
    },
    /// Недопустимые символы.
    #[error("идентификатор внешней стадии допускает только ASCII [a-z0-9_-]")]
    InvalidCharacters,
}

/// Проверенный идентификатор внешней стадии (`[a-z0-9_-]`, 1..=64 байта).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct StageId(String);

impl StageId {
    /// Возвращает строковый идентификатор стадии.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for StageId {
    type Error = StageIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.is_empty() {
            return Err(StageIdError::Empty);
        }
        if value.len() > MAX_STAGE_ID_LEN {
            return Err(StageIdError::TooLong { len: value.len() });
        }
        if !value
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'))
        {
            return Err(StageIdError::InvalidCharacters);
        }
        Ok(Self(value))
    }
}

impl From<StageId> for String {
    fn from(value: StageId) -> Self {
        value.0
    }
}

/// Точка встраивания внешней стадии (`VA2`) в видеоконвейер без смены контракта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalStageInsertionPoint {
    /// До основного ISP по сырой мозаике (например, будущий ИИ-шумодав на cDSP).
    PreIspRaw,
    /// После демозаика в линейном рабочем пространстве (например, боке в Cinematic Mode).
    PostIspLinear,
    /// После кодирования цвета/кривой тона перед композитором/кодером.
    PostIspDisplay,
}

/// Формат буфера `AHardwareBuffer` на границе внешней стадии (`VA2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalBufferKind {
    /// Сырой `AHardwareBuffer` сенсора.
    AhbRawBuffer,
    /// Линейный полуплавающий кадр `RGBA16F`.
    AhbLinearRgba16f,
    /// Готовый выходной кадр `RGBA10_A2` / P010.
    AhbDisplayRgba10,
}

/// Способ синхронизации между Vulkan и внешним узлом (cDSP/HTP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalSyncMode {
    /// Импорт и экспорт через явные `sync_fd` без CPU-копий и блокирующих ожиданий.
    #[default]
    ImportExportSyncFd,
}

/// Контракт описания внешней вычислительной стадии (`VA2`, Hexagon DSP / нейросети).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalVideoStageDescriptor {
    /// Уникальное имя стадии (например, `hexagon-bokeh-v1`).
    pub stage_id: StageId,
    /// Где в конвейере подключается узел.
    pub insertion_point: ExternalStageInsertionPoint,
    /// Формат входного `AHardwareBuffer`.
    pub input_buffer: ExternalBufferKind,
    /// Формат выходного `AHardwareBuffer`.
    pub output_buffer: ExternalBufferKind,
    /// Протокол синхронизации (`sync_fd`).
    pub sync_mode: ExternalSyncMode,
}

// ============================================================================
// VA3: Фокус-трекинг
// ============================================================================

/// Источник целевой точки автофокуса в видео-3A (`VA3`).
///
/// Контракт не привязывает 3A только к последнему тапу: внешний трекер может
/// динамически обновлять цель через `FocusController::refresh`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VideoFocusTargetSource {
    /// Обычный ручной тап пользователя — умолчание.
    #[default]
    ManualTap,
    /// Внешний трекер объекта (`VA3`).
    ExternalTracker {
        /// Стабильный идентификатор отслеживаемого объекта.
        track_id: u64,
        /// Уверенность трекера (`0.0..=1.0`).
        confidence: NormalizedCoord,
    },
}

// ============================================================================
// VA4: Center Stage (динамическое кадрирование в 1080p)
// ============================================================================

/// Включён ли внешний виртуальный центр кадрирования (`VA4`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FramingTrackToggle {
    /// Выключен (обычная стабилизация по центру сенсора) — умолчание.
    #[default]
    Off,
    /// Активен внешний виртуальный центр слежения.
    On,
}

/// Ошибка создания [`FramingZoom`].
#[derive(Debug, Clone, Copy, PartialEq, Error)]
#[error("цифровой масштаб кадрирования Center Stage должен быть конечным и в 1.0..=4.0, получено {value}")]
pub struct FramingZoomError {
    /// Отклонённое значение.
    pub value: f32,
}

/// Множитель кропа для динамического кадрирования (`1.0..=4.0`).
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct FramingZoom(f32);

impl FramingZoom {
    /// Единичный масштаб без дополнительного кропа.
    pub const UNITY: Self = Self(1.0);

    /// Создаёт проверенный множитель кропа.
    pub fn try_new(value: f32) -> Result<Self, FramingZoomError> {
        if value.is_finite() && (1.0..=4.0).contains(&value) {
            Ok(Self(value))
        } else {
            Err(FramingZoomError { value })
        }
    }

    /// Возвращает множитель масштаба.
    pub const fn value(self) -> f32 {
        self.0
    }
}

impl Default for FramingZoom {
    fn default() -> Self {
        Self::UNITY
    }
}

impl TryFrom<f32> for FramingZoom {
    type Error = FramingZoomError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::try_new(value)
    }
}

impl From<FramingZoom> for f32 {
    fn from(value: FramingZoom) -> Self {
        value.0
    }
}

/// Внешний виртуальный центр кропа поверх стабилизации 4K→1080p (`VA4`, Center Stage).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DynamicFramingCenter {
    /// Включено ли слежение за виртуальным центром.
    pub active: FramingTrackToggle,
    /// Нормированный центр окна по X (`0.5` — центр сенсора).
    pub center_x: NormalizedCoord,
    /// Нормированный центр окна по Y (`0.5` — центр сенсора).
    pub center_y: NormalizedCoord,
    /// Дополнительный масштаб кропа.
    pub zoom: FramingZoom,
}

impl Default for DynamicFramingCenter {
    fn default() -> Self {
        Self {
            active: FramingTrackToggle::Off,
            center_x: NormalizedCoord::CENTER,
            center_y: NormalizedCoord::CENTER,
            zoom: FramingZoom::UNITY,
        }
    }
}

// ============================================================================
// VA5: Телеметрия уровней звука (VU-meter)
// ============================================================================

/// Флаг перегрузки сигнала при расчёте уровня звука.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioClipping {
    /// Перегрузки не было.
    #[default]
    Clean,
    /// Обнаружен клиппинг хотя бы в одном канале.
    Clipped,
}

/// Ошибка создания [`AudioLevelSnapshot`].
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum AudioLevelError {
    /// Значение вне допустимого диапазона дБFS или не конечное.
    #[error("уровень звука {value} дБFS вне допустимого диапазона {MIN_AUDIO_DBFS}..=0.0")]
    OutOfRange {
        /// Отклонённое значение.
        value: f32,
    },
    /// RMS превышает пиковый уровень того же канала.
    #[error("RMS ({rms} дБFS) в канале {channel} не может превышать пик ({peak} дБFS)")]
    RmsExceedsPeak {
        /// Индекс канала (`0` или `1`).
        channel: usize,
        /// Значение RMS.
        rms: f32,
        /// Значение пика.
        peak: f32,
    },
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioLevelSnapshotRaw {
    peak_dbfs: [f32; 2],
    rms_dbfs: [f32; 2],
    clipped: bool,
}

/// Без-аллокационный снимок пиков и RMS по каналам для будущего VU-метра (`VA5`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "AudioLevelSnapshotRaw", into = "AudioLevelSnapshotRaw")]
pub struct AudioLevelSnapshot {
    /// Пиковые уровни левого и правого каналов в дБFS (`-144.0..=0.0`).
    peak_dbfs: [f32; 2],
    /// Среднеквадратичные (RMS) уровни в дБFS (`-144.0..=0.0`, не выше пика).
    rms_dbfs: [f32; 2],
    /// Был ли клиппинг в интервале снимка.
    clipped: bool,
}

fn validate_dbfs(value: f32) -> Result<f32, AudioLevelError> {
    if value.is_finite() && (MIN_AUDIO_DBFS..=0.0).contains(&value) {
        Ok(if value == 0.0 { 0.0 } else { value })
    } else {
        Err(AudioLevelError::OutOfRange { value })
    }
}

impl AudioLevelSnapshot {
    /// Тишина (полное отсутствие сигнала, без клиппинга).
    pub const SILENCE: Self = Self {
        peak_dbfs: [MIN_AUDIO_DBFS, MIN_AUDIO_DBFS],
        rms_dbfs: [MIN_AUDIO_DBFS, MIN_AUDIO_DBFS],
        clipped: false,
    };

    /// Проверяет и создаёт снимок уровней звука.
    pub fn try_new(peak_dbfs: [f32; 2], rms_dbfs: [f32; 2], clipping: AudioClipping) -> Result<Self, AudioLevelError> {
        let peaks = [validate_dbfs(peak_dbfs[0])?, validate_dbfs(peak_dbfs[1])?];
        let rms = [validate_dbfs(rms_dbfs[0])?, validate_dbfs(rms_dbfs[1])?];
        for channel in 0..2 {
            if rms[channel] > peaks[channel] {
                return Err(AudioLevelError::RmsExceedsPeak {
                    channel,
                    rms: rms[channel],
                    peak: peaks[channel],
                });
            }
        }
        Ok(Self {
            peak_dbfs: peaks,
            rms_dbfs: rms,
            clipped: matches!(clipping, AudioClipping::Clipped),
        })
    }

    /// Пиковые уровни `[L, R]` в дБFS.
    pub const fn peak_dbfs(&self) -> [f32; 2] {
        self.peak_dbfs
    }

    /// Среднеквадратичные уровни `[L, R]` в дБFS.
    pub const fn rms_dbfs(&self) -> [f32; 2] {
        self.rms_dbfs
    }

    /// Был ли зафиксирован клиппинг.
    pub const fn is_clipped(&self) -> bool {
        self.clipped
    }
}

impl Default for AudioLevelSnapshot {
    fn default() -> Self {
        Self::SILENCE
    }
}

impl TryFrom<AudioLevelSnapshotRaw> for AudioLevelSnapshot {
    type Error = AudioLevelError;

    fn try_from(raw: AudioLevelSnapshotRaw) -> Result<Self, Self::Error> {
        let clipping = if raw.clipped {
            AudioClipping::Clipped
        } else {
            AudioClipping::Clean
        };
        Self::try_new(raw.peak_dbfs, raw.rms_dbfs, clipping)
    }
}

impl From<AudioLevelSnapshot> for AudioLevelSnapshotRaw {
    fn from(value: AudioLevelSnapshot) -> Self {
        Self {
            peak_dbfs: value.peak_dbfs,
            rms_dbfs: value.rms_dbfs,
            clipped: value.clipped,
        }
    }
}

// ============================================================================
// VA6: Ручные видео-помощники (MF, зебра, фокус-пикинг)
// ============================================================================

/// Ошибка создания [`ZebraThresholdIre`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("порог зебры должен быть в диапазоне {MIN_ZEBRA_IRE}..={MAX_ZEBRA_IRE} IRE, получено {value}")]
pub struct ZebraThresholdError {
    /// Отклонённое значение.
    pub value: u8,
}

/// Порог пересвета для зебры в единицах IRE (`70..=105`, задел `VA6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u8", into = "u8")]
pub struct ZebraThresholdIre(u8);

impl ZebraThresholdIre {
    /// Возвращает порог в IRE.
    pub const fn value(self) -> u8 {
        self.0
    }
}

impl TryFrom<u8> for ZebraThresholdIre {
    type Error = ZebraThresholdError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        if (MIN_ZEBRA_IRE..=MAX_ZEBRA_IRE).contains(&value) {
            Ok(Self(value))
        } else {
            Err(ZebraThresholdError { value })
        }
    }
}

impl From<ZebraThresholdIre> for u8 {
    fn from(value: ZebraThresholdIre) -> Self {
        value.0
    }
}

/// Состояние слота помощника видоискателя (`VA6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssistantOverlayToggle {
    /// Отключено (в текущем плане `video` все слоты выключены) — умолчание.
    #[default]
    Off,
    /// Включено (не блокируется ни `View Assist`, ни `ACEScct LOG`).
    On,
}

/// Зарезервированные слоты видео-помощников (`VA6`).
///
/// Отрисовываются поверх превью независимо от `ViewAssistMode` и `ACEScct`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoAssistantFlags {
    /// Слот оверлея ручного фокуса (MF-шкала).
    pub manual_focus_overlay: AssistantOverlayToggle,
    /// Порог зебры пересветов (`None` — выключена).
    pub zebra_ire: Option<ZebraThresholdIre>,
    /// Контурный фокус-пикинг.
    pub focus_peaking: AssistantOverlayToggle,
}
