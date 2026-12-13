//! Словарь слоя `exposure`: закрытые перечни и небольшие вложенные значения записей.
//!
//! Слои 3A пишут числа экспозиции в логарифмической шкале «выдержка × ISO»: `log2` от произведения в с·ISO
//! (`*_log2_s_iso`). Так сравнение двух значений — это разность в EV.

use serde::{Deserialize, Serialize};

use super::super::numbers::{self, array_option};
use crate::record::three_a::InlineList;
use crate::record::three_a::vocab::{LockState, NormalizedRect};

/// Почему на этом кадре посчитана статистика (поле `reason` у вердикта `computed`).
///
/// Перечень шире общего брифа сессии: `cold_start_cover` — кадры скрыты холодным стартом белого (в общем брифе он
/// назван `white_cold_start`), `stream_start` — первый кадр нового потока.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StatsReason {
    /// Очередной кадр периода замера (`statistics_every_n_frames`).
    Periodic,
    /// AE ждёт первую оценку сцены и просит статистику на каждом кадре.
    ColdStart,
    /// Кадры скрыты холодным стартом белого: период сбрасывается на «посчитано».
    ColdStartCover,
    /// Первый кадр нового потока камеры.
    StreamStart,
    /// Идёт предвспышка: движку нужен замер каждого кадра.
    Preflash,
    /// Несколько кадров после предвспышки.
    AfterPreflash,
}

/// Вердикт расписания статистики на кадре. Причина есть только у `computed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "verdict")]
pub enum StatsVerdict {
    /// Статистика посчитана на этом кадре.
    Computed { reason: StatsReason },
    /// Потребность есть, но кадр не очередной в периоде: статистика не считалась.
    SkippedByPeriod,
    /// Потребителей статистики нет (AE выключен или ручной без нужды): статистика не считалась, период не тикает.
    NotNeeded,
}

/// Расписание статистики кадра: вердикт и действующий период замера.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AeStats {
    /// Действующий период замера: статистика раз в столько кадров (`statistics_every_n_frames`, 1…15).
    pub period: u32,
    #[serde(flatten)]
    pub verdict: StatsVerdict,
}

/// Кто ведёт экспозицию по действующему указанию (зеркало `ExposureAuthority`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeAuthority {
    /// Полностью наш AE.
    Automatic,
    /// Полуавтомат: человек держит ISO или выдержку, второе ведёт AE.
    SemiAutomatic,
    /// Всё вручную.
    Manual,
}

/// Идёт ли слежение AE за сценой (зеркало `ExposureTrackingPause`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeTracking {
    /// Слежение идёт.
    Running,
    /// Пауза (приложение в фоне и т. п.): предложения не принимаются.
    Paused,
}

/// Область замера. `request` — номер тапа, который её задал; `rect` — нормированный прямоугольник области.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AeArea {
    /// Весь кадр.
    WholeFrame,
    /// Точка по тапу.
    Point {
        /// Номер тапа (`PointRequestId`).
        request: u64,
        /// Область точки `[x, y, ширина, высота]` в долях кадра, если продюсер её знает.
        #[serde(default, skip_serializing_if = "Option::is_none", with = "array_option")]
        rect: Option<NormalizedRect>,
    },
}

/// Сходимость предложения AE (зеркало `ProposalConvergence`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeConvergence {
    /// Ищет.
    Searching,
    /// Устоялась.
    Settled,
    /// Замок: цель заморожена.
    Holding,
}

/// Надёжность замера (зеркало `MeasurementQuality`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeQuality {
    /// Замер надёжен.
    Measured,
    /// Света пересвечены: цель занижена.
    ClippedHighlights,
    /// Слишком темно: цель занижена.
    TooDark,
}

/// Предложение, опубликованное рендером на кадре (зеркало `ExposureProposal`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeProposalNote {
    /// Время сенсора кадра, по которому предложение измерено, нс.
    pub measured_sensor_ns: i64,
    /// Цель «выдержка × ISO», `log2` с·ISO.
    #[serde(with = "numbers::number")]
    pub target_log2_s_iso: f64,
    /// Сходимость.
    pub convergence: AeConvergence,
    /// Надёжность замера.
    pub quality: AeQuality,
    /// Область замера, по которой предложение посчитано.
    pub area: AeArea,
}

/// Исход замера, поданного в контроллер AE, или причина, по которой кадр не измерен. Ровно те исходы, что считает
/// `AutoExposureCounters` рендера (сверка со старыми счётчиками, E21).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeMeteringVerdict {
    /// Замер принят.
    Accepted,
    /// Замер без результата (ошибка исполнителя замера).
    Failed,
    /// Замер чужой области отброшен.
    RejectedForeignArea,
    /// Устаревший замер отброшен.
    RejectedStale,
    /// Замер проигнорирован: экспозиция ручная.
    IgnoredManual,
    /// Замер проигнорирован: замок держит цель.
    IgnoredHolding,
    /// Кадр пропущен: у кадра нет спаренной выдержки и ISO.
    SkippedNoPairedExposure,
    /// Кадр пропущен: метка экспозиции запроса не вернулась.
    SkippedNoExposureStamp,
    /// Кадр пропущен: исполнитель замера занят.
    SkippedMeterBusy,
    /// Кадр пропущен: область замера построить не удалось.
    SkippedAreaUnavailable,
    /// Статистика отброшена: кадр чужого потока.
    StatisticsStale,
}

/// Результат замера сцены (зеркало `ExposureMeasurement`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeMeasurement {
    /// Что нужно сцене, чтобы средний серый лёг в цель тона, `log2` с·ISO.
    #[serde(with = "numbers::number")]
    pub required_log2_s_iso: f64,
    /// Надёжность замера.
    pub quality: AeQuality,
    /// `log2` яркости области.
    #[serde(with = "numbers::number")]
    pub scene_log2_luminance: f32,
    /// Доля (по весу) пересвеченных ячеек.
    #[serde(with = "numbers::number")]
    pub clipped_fraction: f32,
    /// Доля (по весу) тёмных плиток.
    #[serde(with = "numbers::number")]
    pub dark_fraction: f32,
    /// Вес измеренной части области (1 — вся область).
    #[serde(with = "numbers::number")]
    pub used_weight: f32,
    /// Поправка защиты светов, EV (не больше 0), уже учтённая в `required_log2_s_iso`.
    #[serde(with = "numbers::number")]
    pub protection_ev: f32,
    /// Линейная средняя яркость области.
    #[serde(with = "numbers::number")]
    pub mean_luminance: f32,
    /// Средний уровень зелёного по всей сетке.
    #[serde(with = "numbers::number")]
    pub mean_green_level: f32,
}

/// Исход проверки предложения воротами движка (`ae_proposal_review`), включая то, что было после приёма.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProposalVerdict {
    /// Принято, цель сдвинулась, запрос будет перестроен.
    AcceptedReplanned,
    /// Принято, но сдвиг цели ниже порога `replan_min_change_ev`: цель и запрос прежние.
    AcceptedBelowThreshold,
    /// Ждёт первый результат нового потока: ни принято, ни выброшено.
    WaitingForStreamStart,
    /// Измерено до первого результата нового потока (картинка прошлого потока): отброшено.
    RejectedStale,
    /// Измерено на другой камере, чем текущий поток: отброшено.
    RejectedForeignCamera,
    /// Слежение на паузе: предложение не рассматривалось.
    IgnoredPaused,
}

/// Почему создан запрос (`ae_request.cause`): отправка нового запроса или повтор состояния (FR36).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeRequestCause {
    /// Новый повторяющийся запрос принят бэкендом.
    Submitted,
    /// Повтор запроса, действующего на первом результате нового файла журнала.
    JournalFileStart,
    /// Повтор запроса, действующего на первом результате после включения слоя.
    LayerEnabled,
}

/// Чей запрос (`ae_request.line`): основной сессии, тёплой камеры в ячейке или вторичной камеры двойной съёмки.
///
/// Номер запроса уникален сам по себе; линия нужна инструменту, чтобы не гадать по пустому `last_result` или
/// поколению потока, чей это запрос (запросы тёплых повторяются в начале файла вместе с основным, FR36).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AeRequestLine {
    /// Основная сессия: её кадры идут в видоискатель и запись.
    Primary,
    /// Тёплая камера в ячейке (ждёт повышения при смене объектива).
    Standby,
    /// Вторичная камера двойной съёмки.
    Secondary,
}

/// Метка экспозиции запроса (зеркало `ExposureStamp`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AeStampRecord {
    /// Экспозиция посчитана нашим AE от цели с компенсацией.
    FromTarget {
        /// Компенсация, с которой цель стала запросом, EV.
        #[serde(with = "numbers::number")]
        compensation_ev: f32,
    },
    /// Остальное: ручные значения, вендорский AE.
    Explicit,
}

/// Результат кадра: что вернулось с меткой экспозиции запроса (`exposure_frame.stamp`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum AeStampEcho {
    /// Метка вернулась: экспозиция посчитана от цели с этой компенсацией.
    EchoedFromTarget {
        /// Компенсация, EV.
        #[serde(with = "numbers::number")]
        compensation_ev: f32,
    },
    /// Метка вернулась: экспозиция явная.
    EchoedExplicit,
    /// Метка потеряна (причину различает `origin` записи).
    Lost,
}

/// Откуда взяты выдержка и ISO сенсорного запроса (`ae_request.source`).
///
/// Причину ПЕРЕОТПРАВКИ запроса (новый поток, компенсация, защита от мерцания) журнал не называет: движок сравнивает
/// запрос целиком и причину не знает. Она видна по соседним полям записи (`stamp.compensation_ev`, `flicker`,
/// `stream_generation`) и по разнице с прежним `ae_request`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AeRequestSource {
    /// Наш AE по предложению рендера (включая полуавтомат: второе значение держит человек, см. `split.anchor`).
    Auto {
        /// Время сенсора измеренного кадра предложения, нс (нет — цель из памяти потока или конфига).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        measured_sensor_ns: Option<i64>,
        /// Цель, `log2` с·ISO.
        #[serde(default, skip_serializing_if = "Option::is_none", with = "numbers::number_option")]
        target_log2_s_iso: Option<f64>,
    },
    /// Человек задал и ISO, и выдержку.
    Manual,
}

/// Экспозиция в запросе (зеркало `ExposurePlan`). Пишется плоско в запись `ae_request` с признаком `plan`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "plan")]
pub enum AeRequestExposure {
    /// Сенсор вручную (`AE_MODE_OFF`): выдержка и ISO заданы нашим AE или человеком.
    Sensor {
        /// Выдержка запроса, нс.
        exposure_ns: i64,
        /// ISO запроса.
        iso: u32,
        /// Откуда взяты значения.
        source: AeRequestSource,
    },
    /// Вендорский AE камеры (`AE_MODE_ON`): выдержки и ISO в запросе нет, их выбирает HAL.
    VendorAuto {
        /// Компенсация экспозиции в шагах HAL.
        compensation_steps: i32,
        /// Замок экспозиции.
        lock: LockState,
    },
}

/// Что закреплено человеком при делёже «выдержка × ISO» (`split.anchor`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitAnchorKind {
    /// Ничего: делёж свободный.
    Free,
    /// Человек закрепил ISO.
    Iso,
    /// Человек закрепил выдержку.
    Shutter,
    /// Человек закрепил и ISO, и выдержку: делить нечего.
    Both,
}

/// Достижимые произведения «выдержка × ISO» при действующем запросе (зеркало `ProductReach`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum AeReach {
    /// Пределов нет.
    Unbounded,
    /// Между самым тёмным и самым светлым достижимым произведением, `log2` с·ISO.
    Between {
        /// Самое тёмное достижимое.
        #[serde(with = "numbers::number")]
        darkest_log2_s_iso: f64,
        /// Самое светлое достижимое.
        #[serde(with = "numbers::number")]
        brightest_log2_s_iso: f64,
    },
}

/// Режим выдержки в темноте (состояние гистерезиса `LowLightShutterState`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LowLightShutter {
    /// Держим частоту кадров.
    FastFrameRate,
    /// Выдержка удлинена ради света.
    ExtendedShutter,
}

/// Какой параметр поправлен при построении запроса (зеркало `ControlParameter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdjustedParameter {
    Iso,
    Shutter,
    Focus,
    ExposureTarget,
    ExposureBias,
    White,
}

/// Почему значение поправлено (зеркало `AdjustmentReason`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdjustmentCause {
    BelowCameraRange,
    AboveCameraRange,
    LimitedByFrameDuration,
    LimitedByPreviewShutterCap,
    QuantizedToStep,
    NotSupportedByCamera,
    IgnoredWhileExposureFullyManual,
    TargetNotReached,
    BelowWhiteLimit,
    AboveWhiteLimit,
}

/// Одна поправка запроса: что хотели, что поставили и почему.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeAdjustment {
    /// Какой параметр.
    pub parameter: AdjustedParameter,
    /// Запрошенное значение (единицы параметра).
    #[serde(with = "numbers::number")]
    pub requested: f64,
    /// Применённое значение.
    #[serde(with = "numbers::number")]
    pub applied: f64,
    /// Причина поправки.
    pub cause: AdjustmentCause,
}

/// Сколько поправок помещается в запись запроса. Доказанный максимум по коду движка — 4: полностью ручной план даёт
/// ISO (1) + выдержку (до 2: диапазон камеры и потолок режима) + компенсацию при ручной экспозиции (1); план нашего AE —
/// до 3 (закреплённая выдержка 2 + недобор цели 1). Шесть — с запасом на рост. Больше — запись не собрана (потеря видна
/// в итоге, а связь по `ticket` рвётся), поэтому запас дешевле потери.
pub const AE_ADJUSTMENT_CAPACITY: usize = 6;

/// Разбивка запроса: как произведение «выдержка × ISO» поделено и что ограничило результат.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AeSplit {
    /// Что закреплено человеком; нет — запрос без делёжа (вендорский AE).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<SplitAnchorKind>,
    /// Достижимые произведения при этом запросе (по ним рендер ограничивает остаточную подтяжку).
    pub reach: AeReach,
    /// Режим выдержки в темноте, если решал наш AE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub low_light: Option<LowLightShutter>,
    /// Потолок выдержки «резкость при движении» (видео, свободный делёж), если он вообще применим.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_cap: Option<MotionCapState>,
    /// Поправки, которые движок внёс в значения (пусто — не вносил).
    #[serde(default, skip_serializing_if = "InlineList::is_empty")]
    pub adjustments: InlineList<AeAdjustment, AE_ADJUSTMENT_CAPACITY>,
}

/// Действует ли потолок выдержки «резкость при движении».
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MotionCapState {
    /// Потолок выключен или не применим к этому запросу.
    Inactive,
    /// Потолок ограничил выдержку.
    Applied,
}

/// Последний результат повторяющегося запроса, который видел движок на момент отправки (якорь запроса).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResultAnchor {
    /// Номер кадра Camera2 (`frame_number`).
    pub frame_number: i64,
    /// Время сенсора кадра, нс.
    pub sensor_ns: i64,
}
