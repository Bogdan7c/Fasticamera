//! Словарь шумодава снимка и вида DNG на границе плана, рендера и записи (сессия 10 `denoise`).
//!
//! Здесь живут только значения и исходы: какой режим шумодава и DNG заказан в момент нажатия,
//! сколько кадров разбега реально прошло перед выбранным кадром, и в какой шкале лежат отсчёты DNG.

use serde::Serialize;

/// Пространственно-временной режим шумодава для снимка (DN8, DN81, DN114).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StillDenoiseMode {
    /// Шумодав выключен: снимок проявляется по прежнему пути из сырых отсчётов сенсора без разбега.
    #[default]
    Off,
    /// `HotPixels + Anchored CR5 + Bilateral 5×5`.
    Bilateral5x5,
    /// `HotPixels + Anchored CR5 + ChromaOnlyHalfRes 5×5`.
    ChromaOnlyHalfRes,
    /// `HotPixels + Anchored CR5 + Bilateral 3×3`.
    Bilateral3x3,
    /// `HotPixels + Anchored CR5 + ChromaOnlyHalfRes 3×3`.
    ChromaOnlyHalfRes3x3,
}

impl StillDenoiseMode {
    /// Включён ли шумодав снимка.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

/// Политика совмещения кадров в разбеге снимка (DN104).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StillDenoiseAlignment {
    /// Гироскоп + встроенное GPU-совмещение по картинке.
    #[default]
    GyroAndImage,
    /// Только предсказание по гироскопу.
    GyroOnly,
}

/// Вид файла DNG (DN9): нетронутый кадр сенсора или очищенная шумодавом мозаика.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DngOutputMode {
    /// Нетронутый кадр сенсора как снят, с сенсорным `NoiseProfile`.
    #[default]
    Untouched,
    /// Мозаика после шумодава, переведённая обратно в целочисленные отсчёты с `NoiseReductionApplied = 1/1`.
    Cleaned,
}

/// Сила базового шумодава для снимка (`DN124`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StillDenoiseStrength {
    Light,
    #[default]
    Standard,
    Strong,
}

/// Режим политики шумодава на снимке (`DN113`, `DN118`, `DN120`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StillDenoisePolicy {
    /// Авто-политика: одиночные фото всегда полные (`DN118`), быстрая серия сжимает разбег (`DN120`).
    #[default]
    Auto,
    /// Ручное управление слоями: разбег и проходы строго по тумблерам пользователя.
    Manual,
}

/// Состояние отдельного слоя шумодава в плане снимка.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StillDenoiseLayerToggle {
    #[default]
    On,
    Off,
}

impl StillDenoiseLayerToggle {
    /// Включён ли слой.
    pub const fn is_on(self) -> bool {
        matches!(self, Self::On)
    }
}

/// Настройки шумодава, зафиксированные в плане снимка на момент нажатия.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
pub struct StillDenoisePlan {
    /// Активный режим шумодава (повторяет настройку фото).
    pub mode: StillDenoiseMode,
    /// Выбранная сила шумодава (`Light / Standard / Strong`, решение `DN124`).
    pub strength: StillDenoiseStrength,
    /// Политика совмещения кадров разбега.
    pub alignment: StillDenoiseAlignment,
    /// Автоматическая или ручная политика шумодава (`DN118` / `DN120`).
    pub policy: StillDenoisePolicy,
    /// Состояние слоя горячих/холодных пикселей (при `policy = Manual`).
    pub hot_pixels: StillDenoiseLayerToggle,
    /// Состояние временного слоя CR5 (при `policy = Manual`).
    pub temporal: StillDenoiseLayerToggle,
    /// Состояние пространственного прохода (при `policy = Manual`).
    pub spatial: StillDenoiseLayerToggle,
    /// Явное число кадров разбега перед выбранным (`None` — брать значение из конфига рендера, по умолчанию 4).
    pub runup_frames: Option<u8>,
}

impl StillDenoisePlan {
    /// Активен ли хотя бы один слой шумодава с учётом главного режима `mode` и политики (`Auto` / `Manual`).
    pub const fn is_any_layer_active(&self) -> bool {
        if !self.mode.is_enabled() {
            return false;
        }
        match self.policy {
            StillDenoisePolicy::Auto => true,
            StillDenoisePolicy::Manual => self.hot_pixels.is_on() || self.temporal.is_on() || self.spatial.is_on(),
        }
    }
}

/// Причина, по которой разбег по кольцу перед выбранным кадром не выполнялся.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StillRunupSkipReason {
    /// Шумодав для этого снимка выключен.
    DenoiseDisabled,
    /// Снимок со вспышкой: соседние кадры кольца освещены иначе и не подмешиваются (DN14d / сессия 10).
    FlashFrame,
    /// Длина разбега явно задана нулевой (`0`).
    ConfiguredZero,
    /// Быстрая серия снимков (`StillBurst`, `DN120`): разбег сжат до 0 ради темпа серии.
    BurstMode,
    /// Временной слой явно отключён в ручном режиме (`Manual`, `DN113`).
    TemporalLayerDisabled,
    /// В кольце перед выбранным кадром не оказалось ни одного годного предшественника.
    RingHadNoPredecessors,
    /// У кадра отсутствует модель шума — шумодав уходит в чистый байпас без разбега.
    NoiseModelUnavailable,
}

/// Честный исход разбега шумодава снимка по кольцу (для диагностики и отчёта).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum StillRunupOutcome {
    /// Прогнаны все заказанные кадры разбега перед выбранным.
    Full { frames_used: u8 },
    /// В кольце оказалось меньше годных предшественников, чем заказано: снято сразу без ожидания.
    Short { frames_used: u8, requested: u8 },
    /// Разбег не выполнялся по явной причине.
    Skipped { reason: StillRunupSkipReason },
}

impl Default for StillRunupOutcome {
    fn default() -> Self {
        Self::Skipped {
            reason: StillRunupSkipReason::DenoiseDisabled,
        }
    }
}

/// Состояние отсчётов [`crate::shot::RawSamples16`], переданных в запись DNG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum DngSampleState {
    /// Нетронутые отсчёты сенсора в исходной шкале.
    #[default]
    Untouched,
    /// Очищенные шумодавом отсчёты, масштабированные на `level_scale` (например, `64` для 10-битного сенсора),
    /// чтобы сохранить точность в тенях в 16-битном DNG; `BlackLevel` и `WhiteLevel` масштабируются на то же число.
    Cleaned { level_scale: u16 },
}
