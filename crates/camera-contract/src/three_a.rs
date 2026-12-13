//! Словарь автоматики 3A (сессия 08): намерения «куда фокусироваться и мерить», состояния
//! из результатов HAL, возможности 3A камеры и серия с брекетингом (V10).
//!
//! Разделение ответственности (решения 9, 63–66):
//! - фокус — вендорский AF через HAL; экспозиция — наш AE (08a, в 08 временно вендорский);
//!   баланс белого — отдельный владелец белого в `camera-core` (контракт `white`), своего оценщика света нет;
//! - здесь только нейтральные типы: ни Camera2, ни GPU.

use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use thiserror::Error;

use crate::capabilities::Rational;
use crate::control::{ExposureTime, Iso};
use crate::exposure_stamp::{ExposureStamp, FrameExposureStamp};
use crate::flash::{FlashResult, FlashShotId};
use crate::lens_echo::LensResultEcho;
use crate::request_ticket::RequestTicket;

/// Профиль автоматики (V6): скорость адаптации AE/AWB и допустимость скачков.
/// В 08 реализуется `Photo`, но каждый контракт принимает профиль с первого дня.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreeAProfile {
    /// Фото: быстрая сходимость, скачок после тапа допустим.
    Photo,
    /// Видео: медленная плавная адаптация, без скачков и «дыхания».
    Video,
}

/// Почему точка или регион замера отвергнуты.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum InvalidMeteringRegion {
    #[error("координата {value} вне [0, 1]")]
    CoordinateOutOfRange { value: f32 },
    #[error("размер региона {fraction} вне (0, 1]")]
    SizeOutOfRange { fraction: f32 },
}

/// Точка в нормированных координатах **активной области сенсора** в осях сенсора
/// (до поворота на экран): (0, 0) — левый верхний угол, (1, 1) — правый нижний.
/// Перевод из точки касания на экране (поворот, кадрирование) — забота экрана камеры (12).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct SensorPoint {
    x: f32,
    y: f32,
}

impl SensorPoint {
    pub const CENTER: SensorPoint = SensorPoint { x: 0.5, y: 0.5 };

    pub fn new(x: f32, y: f32) -> Result<Self, InvalidMeteringRegion> {
        for value in [x, y] {
            if !(0.0..=1.0).contains(&value) {
                return Err(InvalidMeteringRegion::CoordinateOutOfRange { value });
            }
        }
        Ok(Self { x, y })
    }

    pub fn x(self) -> f32 {
        self.x
    }

    pub fn y(self) -> f32 {
        self.y
    }
}

/// Квадратный (в пикселях сенсора) регион замера/фокуса вокруг точки.
/// `size_fraction` — сторона как доля **меньшей** стороны активной области; регион у края
/// обрезается по границе, а не сдвигается (так точка тапа остаётся центром замера).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct MeteringRegion {
    center: SensorPoint,
    size_fraction: f32,
}

impl MeteringRegion {
    pub fn new(center: SensorPoint, size_fraction: f32) -> Result<Self, InvalidMeteringRegion> {
        if !(size_fraction > 0.0 && size_fraction <= 1.0) {
            return Err(InvalidMeteringRegion::SizeOutOfRange {
                fraction: size_fraction,
            });
        }
        Ok(Self { center, size_fraction })
    }

    pub fn center(self) -> SensorPoint {
        self.center
    }

    pub fn size_fraction(self) -> f32 {
        self.size_fraction
    }
}

/// Номер запроса «сфокусируйся сюда». Новый тап — новый номер, поэтому повтор того же
/// желаемого состояния не перезапускает фокус (движок уровневый: сравнивает номер).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PointRequestId(pub u64);

/// Куда смотрит автоматика фокуса и экспозиции.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum PointOfInterest {
    /// Непрерывный автофокус и замер по всему кадру (состояние по умолчанию).
    WholeFrame,
    /// Тап: однократный фокус и замер в регионе (iOS: жёлтый квадрат).
    Point {
        region: MeteringRegion,
        request: PointRequestId,
    },
}

/// Блокировка AE/AF (iOS: долгий тап, плашка «AE/AF LOCK»).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AeAfLock {
    Unlocked,
    /// Фокус и экспозиция держатся при смене сцены, пока пользователь не снимет блокировку
    /// или не сменится камера (решение о сбросе — конфиг `camera-core`).
    Locked,
}

/// Состояние автофокуса из результата (`ACAMERA_CONTROL_AF_STATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfState {
    Inactive,
    PassiveScan,
    PassiveFocused,
    PassiveUnfocused,
    ActiveScan,
    FocusedLocked,
    NotFocusedLocked,
}

/// Состояние вендорского AE (`ACAMERA_CONTROL_AE_STATE`). Нужно только временному
/// вендорскому AE 08 и диагностике; наш AE (08a) его не читает.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeState {
    Inactive,
    Searching,
    Converged,
    Locked,
    FlashRequired,
    Precapture,
}

/// Движется ли объектив (`ACAMERA_LENS_STATE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensState {
    Stationary,
    Moving,
}

/// Мерцание сцены по детектору HAL (`ACAMERA_STATISTICS_SCENE_FLICKER`) — вход для 08a.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SceneFlicker {
    None,
    Mains50Hz,
    Mains60Hz,
}

/// Частота сети для защиты от мерцания ламп (решение 67: по умолчанию 50 Гц).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MainsFrequency {
    #[serde(rename = "50hz")]
    Hz50,
    #[serde(rename = "60hz")]
    Hz60,
}

/// Защита от мерцания ламп так, как её видит человек: «Выкл / 50 Гц / 60 Гц» (решения 67, 77).
///
/// Один выбор вместо пары «политика + частота»: невозможно сказать «защищать, но без частоты».
/// Начальное значение берётся из конфига, команда `SetFlickerProtection` меняет его на лету.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "mains")]
pub enum FlickerProtectionSetting {
    /// Защиты нет: выдержка свободна до предела кадра, вендорский AE не просят подавлять полосы.
    Off,
    /// Выдержка кратна полупериоду сети этой частоты (10 мс при 50 Гц, 8,33 мс при 60 Гц).
    Protect(MainsFrequency),
}

/// Приоритет автоэкспозиции фото в темноте (сессия 08d): плавность 60 к/с против минимального ISO.
///
/// Команда `SetLowLightPriority` меняет политику на лету из настроек приложения.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum LowLightPriority {
    /// Сначала держим номинальные к/с (60 к/с) до порога ISO, затем удлиняем выдержку до потолка с рук.
    FrameRateFirst { iso_threshold: u32 },
    /// Сначала удлиняем выдержку до потолка с рук (минимум ISO и шума), 60 к/с — только на свету.
    ShutterFirst,
}

impl LowLightPriority {
    /// Порог ISO по умолчанию для режима «сначала 60 к/с».
    pub const DEFAULT_ISO_THRESHOLD: u32 = 800;
}

impl Default for LowLightPriority {
    fn default() -> Self {
        Self::FrameRateFirst {
            iso_threshold: Self::DEFAULT_ISO_THRESHOLD,
        }
    }
}

/// Автоматическое снижение частоты кадров видео в темноте (`Auto Low Light FPS`, по умолчанию `Off`).
///
/// При `Off` (по умолчанию) выдержка жёстко ограничена `1 / fps`. При `AllowDropTo` наш AE в
/// темноте (с гистерезисом по освещённости) вправе удлинять выдержку и длительность кадра до `1 / floor_fps`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum VideoAutoLowLightFps {
    #[default]
    Off,
    AllowDropTo {
        floor_fps: u32,
    },
}

impl VideoAutoLowLightFps {
    /// Максимально допустимая длительность кадра при снижении FPS в темноте (`None`, если `Off` или `floor_fps == 0`).
    pub const fn floor_frame_duration(self) -> Option<Duration> {
        match self {
            Self::Off => None,
            Self::AllowDropTo { floor_fps } if floor_fps > 0 => {
                Some(Duration::from_nanos(1_000_000_000 / (floor_fps as u64)))
            }
            Self::AllowDropTo { .. } => None,
        }
    }
}

/// Потолок авто-выдержки видео ради резкости кадра при движении (решение владельца для режимов
/// стабилизации `Action` и `Horizon`).
///
/// Стабилизатор выравнивает траекторию, но не лечит смаз внутри кадра: при длинной выдержке (1/60 с и более)
/// движущаяся сцена смазана, а стабилизатор после этого «держит» смазанную картинку. Поэтому при достаточном
/// свете наш AE не берёт выдержку длиннее потолка, а недостающий свет добирает ISO.
///
/// В темноте потолок отпускается **плавно**: когда для нужной яркости ISO пришлось бы поднять выше порога
/// (порог ISO низкосветовой политики), выдержка растёт пропорционально недостатку света, а ISO остаётся на
/// пороге — без скачка. Действует только в видео при авто-выдержке; ручная выдержка и закреплённый ISO
/// потолком не ограничиваются.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize)]
#[serde(rename_all = "snake_case", tag = "mode")]
pub enum MotionShutterCap {
    /// Потолка нет (обычная стабилизация и «выключено»).
    #[default]
    Off,
    /// Не длиннее этой выдержки, пока хватает света.
    Max { shutter: ExposureTime },
}

impl MotionShutterCap {
    /// Потолок режимов `Action` и `Horizon`: 1/120 с (8 333 333 нс — ровно полупериод сети 60 Гц).
    pub const ACTION_AND_HORIZON: Self = Self::Max {
        shutter: ExposureTime::from_nonzero_nanos(Self::ACTION_AND_HORIZON_NANOS),
    };

    const ACTION_AND_HORIZON_NANOS: std::num::NonZeroU64 = match std::num::NonZeroU64::new(1_000_000_000 / 120) {
        Some(nanos) => nanos,
        None => unreachable!(),
    };

    /// Длительность потолка; `None`, если потолка нет.
    pub fn max_shutter(self) -> Option<Duration> {
        match self {
            Self::Off => None,
            Self::Max { shutter } => Some(shutter.duration()),
        }
    }
}

/// Внешняя цель следящего фокуса (хук `VA3`: тап по объекту или будущий CV-трекинг).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ExternalFocusTarget {
    pub region: MeteringRegion,
    pub request: PointRequestId,
}

/// Почтовый ящик внешней цели фокуса (`VA3`): последний писатель побеждает, `None` возвращает обычный CAF.
#[derive(Debug, Clone, Default)]
pub struct FocusTargetSlot {
    slot: DirectiveSlot<Option<ExternalFocusTarget>>,
}

impl FocusTargetSlot {
    pub fn new() -> Self {
        Self {
            slot: DirectiveSlot::new(),
        }
    }

    /// Публикует новую цель следящего фокуса (`None` снимает внешнюю цель).
    pub fn set(&self, target: Option<ExternalFocusTarget>) -> DirectiveGeneration {
        self.slot.publish(target)
    }

    /// Возвращает актуальное поколение и цель, если она задана.
    pub fn newer_than(
        &self,
        seen: Option<DirectiveGeneration>,
    ) -> Option<(DirectiveGeneration, Option<ExternalFocusTarget>)> {
        self.slot.newer_than(seen)
    }

    /// Последнее опубликованное значение (если публиковалось хотя бы раз).
    pub fn latest(&self) -> Option<(DirectiveGeneration, Option<ExternalFocusTarget>)> {
        self.slot.latest()
    }
}

/// Номер публикации в [`DirectiveSlot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct DirectiveGeneration(pub u64);

/// Нейтральный «почтовый ящик» между потоками (решение 64): писатель кладёт последнее
/// указание, читатель забирает самое свежее. Без очереди — промежуточные значения не нужны.
/// Замок держится только на копирование значения, никто никого не ждёт.
#[derive(Debug)]
pub struct DirectiveSlot<T> {
    shared: Arc<Mutex<SlotState<T>>>,
}

#[derive(Debug)]
struct SlotState<T> {
    generation: u64,
    value: Option<T>,
}

impl<T> Clone for DirectiveSlot<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T: Copy> Default for DirectiveSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy> DirectiveSlot<T> {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(SlotState {
                generation: 0,
                value: None,
            })),
        }
    }

    /// Положить новое указание; возвращает его поколение (первое — 1).
    pub fn publish(&self, value: T) -> DirectiveGeneration {
        // Отравленный замок здесь безопасен: состояние — пара копируемых полей, частично
        // записанным оно быть не может, поэтому продолжаем с ним, а не паникуем.
        let mut state = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        state.generation += 1;
        state.value = Some(value);
        DirectiveGeneration(state.generation)
    }

    /// Самое свежее указание с его поколением; `None`, пока ничего не публиковали.
    pub fn latest(&self) -> Option<(DirectiveGeneration, T)> {
        let state = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        state.value.map(|value| (DirectiveGeneration(state.generation), value))
    }

    /// Указание новее `seen` (для читателя, который уже применил `seen`).
    pub fn newer_than(&self, seen: Option<DirectiveGeneration>) -> Option<(DirectiveGeneration, T)> {
        self.latest().filter(|(generation, _)| Some(*generation) > seen)
    }
}

/// Поддержка компенсации экспозиции вендорским AE (`aeCompensationRange`/`Step`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "support")]
pub enum ExposureCompensationSupport {
    /// Диапазон `[0, 0]` — компенсации нет.
    NotSupported,
    /// Диапазон в шагах и размер шага в EV (OnePlus 11: −18…18 по 1/6).
    Supported {
        min_steps: i32,
        max_steps: i32,
        step_ev: Rational,
    },
}

/// Сколько регионов принимает каждая автоматика (`ACAMERA_CONTROL_MAX_REGIONS`: AE, AWB, AF).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct MaxRegions {
    pub auto_exposure: u32,
    pub auto_white_balance: u32,
    pub auto_focus: u32,
}

/// Режим автофокуса HAL (`ACAMERA_CONTROL_AF_MODE`), который камера объявила.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AfModeSupport {
    Off,
    Auto,
    Macro,
    ContinuousVideo,
    ContinuousPicture,
    ExtendedDepthOfField,
}

/// Режим антибандинга HAL (`aeAvailableAntibandingModes`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AntibandingModeSupport {
    Off,
    Hz50,
    Hz60,
    Auto,
}

/// Блокировка, объявленная камерой (`aeLockAvailable`, `awbLockAvailable`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockSupport {
    Available,
    NotAvailable,
}

/// Возможности автоматики 3A камеры (из характеристик HAL).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ThreeACapabilities {
    pub exposure_compensation: ExposureCompensationSupport,
    pub max_regions: MaxRegions,
    pub af_modes: Vec<AfModeSupport>,
    pub ae_lock: LockSupport,
    pub antibanding_modes: Vec<AntibandingModeSupport>,
}

impl ThreeACapabilities {
    /// Камера без объявленной автоматики (честный ноль, а не выдумка).
    pub fn none() -> Self {
        Self {
            exposure_compensation: ExposureCompensationSupport::NotSupported,
            max_regions: MaxRegions::default(),
            af_modes: Vec::new(),
            ae_lock: LockSupport::NotAvailable,
            antibanding_modes: Vec::new(),
        }
    }

    pub fn supports_af_mode(&self, mode: AfModeSupport) -> bool {
        self.af_modes.contains(&mode)
    }
}

/// Номер серии с брекетингом.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BurstId(pub u64);

/// Экспозиция одного кадра серии.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
pub struct BracketExposure {
    pub exposure_time: ExposureTime,
    pub iso: Iso,
}

/// Почему серия отвергнута до камеры.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum InvalidBracket {
    #[error("в серии нет кадров")]
    Empty,
    #[error("в серии {frames} кадров, предел {limit}")]
    TooManyFrames { frames: usize, limit: usize },
}

/// Намерение «N кадров с заданными экспозициями» (V10, `PER_FRAME_CONTROL`).
/// Каждая экспозиция приходит в результате ровно на свой кадр серии (проверяет smoke `3a`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExposureBracket {
    frames: Vec<BracketExposure>,
}

impl ExposureBracket {
    /// `limit` — предел длины серии из конфига движка (бюджет пула RAW-кадров).
    pub fn new(frames: Vec<BracketExposure>, limit: usize) -> Result<Self, InvalidBracket> {
        if frames.is_empty() {
            return Err(InvalidBracket::Empty);
        }
        if frames.len() > limit {
            return Err(InvalidBracket::TooManyFrames {
                frames: frames.len(),
                limit,
            });
        }
        Ok(Self { frames })
    }

    pub fn frames(&self) -> &[BracketExposure] {
        &self.frames
    }
}

/// Откуда пришёл результат: какой запрос его породил. Без этого кадры серии и кадр
/// триггера фокуса не отличить от повторяющегося потока.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum RequestOrigin {
    /// Повторяющийся запрос потока.
    Repeating,
    /// Разовый запрос с триггером автофокуса для тапа `request`.
    FocusTrigger { request: PointRequestId },
    /// Кадр `index` серии `burst`.
    Burst { burst: BurstId, index: u32 },
    /// Разовый кадр со вспышкой снимка `shot` (14d). Видоискатель его не показывает,
    /// кольцо снимков отдаёт его только по этой метке.
    FlashStill { shot: FlashShotId },
    /// HAL отдал результат, но запрос не опознан (контекст не прочитан) — со счётчиком.
    Unknown,
}

/// Состояние автоматики, которое HAL сообщил в результате одного кадра.
/// `None` в поле — HAL ключ не отдал (в RAW-only сессии AF_STATE нет вовсе, факт 08).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ThreeAResultState {
    pub af_state: Option<AfState>,
    pub ae_state: Option<AeState>,
    pub lens_state: Option<LensState>,
    /// Фактическая дистанция фокуса объектива на этом кадре, диоптрии.
    pub focus_distance_diopters: Option<f32>,
    pub scene_flicker: Option<SceneFlicker>,
    /// Что HAL сообщил о вспышке на этом кадре (14d); по нему кадр опознаётся как освещённый.
    pub flash: FlashResult,
    pub origin: RequestOrigin,
    /// С какой компенсацией EV посчитана экспозиция запроса этого кадра (14q): метку ставит движок, бэкенд
    /// возвращает. Это не ключ HAL — как и `origin`, её знает слой колбэков.
    pub exposure_stamp: FrameExposureStamp,
    /// Номер повторяющегося запроса, породившего кадр (FR40): движок присвоил его при отправке, бэкенд вернул
    /// эхом. `Some` только у результата повторяющегося запроса, запись которого жива в таблице происхождений
    /// (то же условие, при котором метка экспозиции `Echoed`); у разовых запросов, вытесненных записей и
    /// результатов без контекста — `None`. Не ключ HAL, как и `origin`. Пустой номер не пишется в сериализацию.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_ticket: Option<RequestTicket>,
    /// Что объектив сообщил о себе на этом кадре: режим OIS и фокусное расстояние (журнал полёта, E30).
    /// Пустое эхо не пишется в сериализацию, а старые записи без него читаются как пустое.
    #[serde(default, skip_serializing_if = "LensResultEcho::is_unreported")]
    pub lens_echo: LensResultEcho,
}

impl ThreeAResultState {
    /// Результат, в котором HAL не сообщил ничего об автоматике, а метка экспозиции запроса не вернулась.
    pub fn unreported(origin: RequestOrigin) -> Self {
        Self {
            af_state: None,
            ae_state: None,
            lens_state: None,
            focus_distance_diopters: None,
            scene_flicker: None,
            flash: FlashResult::UNREPORTED,
            origin,
            exposure_stamp: FrameExposureStamp::Lost,
            request_ticket: None,
            lens_echo: LensResultEcho::UNREPORTED,
        }
    }

    /// То же состояние с вернувшимся номером повторяющегося запроса.
    pub fn with_request_ticket(self, ticket: RequestTicket) -> Self {
        Self {
            request_ticket: Some(ticket),
            ..self
        }
    }

    /// То же состояние с вернувшейся меткой экспозиции запроса.
    pub fn with_exposure_stamp(self, stamp: ExposureStamp) -> Self {
        Self {
            exposure_stamp: FrameExposureStamp::echoed(stamp),
            ..self
        }
    }
}

#[cfg(test)]
#[path = "three_a_tests.rs"]
mod tests;
