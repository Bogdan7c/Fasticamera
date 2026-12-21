//! Перечень записей-входов журнала и разметка «вход или нет» (E133).
//!
//! # Что такое вход
//! Вход — то, что пришло в приложение СНАРУЖИ: человек (команда, которую принял её владелец — движок камеры,
//! настройки, вид картинки), железо (кадр и время его прихода, ответ камеры, датчики), окружение (нагрев, питание) и
//! время доставки датчиков потребителю. Решения нынешних алгоритмов (что выбрал автомат, что применил стабилизатор)
//! входом НЕ являются: порт камеры на ПК обязан считать их сам (FR50) и сверяться с ними только на приёмке.
//!
//! # Как это закреплено
//! У каждого варианта каждой записи основы есть исчерпывающий `match` без `_ =>` (см. `input_class`): новый вариант
//! не соберётся, пока ему не сказали «вход или нет». Входы названы единым перечнем [`InputKind`]; читатель входов
//! ([`crate::input_reader`]) разбирает только строки этих видов, остальные пропускает по `k` и подвиду, не разбирая тела.
//!
//! Записи слоёв (скорость и кодер, стабилизация, обработка, 3A, сводки шейдеров) и события самого журнала — решения
//! или наблюдения, поэтому не входы целиком: их класс определяет тип очереди (`QueuedRecord::input_class`).

/// Класс записи: вход или нет. Свой тип вместо `Option<InputKind>`, чтобы на месте вызова читалось намерение.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputClass {
    /// Запись — вход названного вида.
    Input(InputKind),
    /// Запись — не вход (решение алгоритма, измерение скорости, событие сбоя, состояние кодера и т. п.).
    NotInput,
}

impl InputClass {
    /// Вид входа, если запись — вход.
    pub fn input_kind(self) -> Option<InputKind> {
        match self {
            Self::Input(kind) => Some(kind),
            Self::NotInput => None,
        }
    }
}

/// Как вид входа записан в строке: поле `k` и, если у вида есть подвид, имя подвида (значение поля `action` или
/// `event`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct InputWireName {
    /// Значение поля `k`.
    pub kind: &'static str,
    /// Значение подвида: поле `action` у `k = "action"`, поле `event` у `k = "event"`; у прочих видов подвида нет.
    pub subkind: Option<&'static str>,
}

impl InputWireName {
    const fn plain(kind: &'static str) -> Self {
        Self { kind, subkind: None }
    }

    const fn action(subkind: &'static str) -> Self {
        Self {
            kind: "action",
            subkind: Some(subkind),
        }
    }

    const fn event(subkind: &'static str) -> Self {
        Self {
            kind: "event",
            subkind: Some(subkind),
        }
    }
}

/// Вид записи-входа. Один вариант — один вид строки журнала (`k` плюс подвид).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum InputKind {
    // Железо и окружение.
    /// Приход кадра камеры (`camera_frame`): время железа.
    CameraFrame,
    /// Показание монитора нагрева и батареи (`power_sample`).
    PowerSample,
    /// Ток и напряжение батареи (`battery_current`).
    BatteryCurrent,
    /// Смена уровня нагрева (событие `thermal_changed`).
    ThermalChanged,
    /// Время доставки датчиков потребителю на кадре (`sensor_delivery`, E143).
    SensorDelivery,
    // Человек: действия над записью и кадром.
    RecordStart,
    RecordPause,
    RecordResume,
    RecordStop,
    PhotoInRecording,
    MeteringPoint,
    MeteringPointReset,
    ExposureBias,
    ManualExposure,
    WhiteTake,
    WhiteFollow,
    WhiteFollowPause,
    WhiteManual,
    /// Удерживаемое белое, повторённое в начале файла (`white_held`): значение, а не просьба.
    WhiteHeld,
    WhiteAdjust,
    Torch,
    /// Намерение объектива, как его получил движок (`lens_intent`).
    LensIntent,
    /// Пауза слежения автоэкспозиции, поставленная человеком (`exposure_tracking_pause`).
    ExposureTrackingPause,
    // Человек: настройки и вид картинки.
    /// Изменение настроек приложения (`settings_change`).
    SettingsChange,
    /// Действующие настройки целиком (`settings_state`): состояние в силе на начало файла журнала.
    SettingsState,
    /// Рецепт вида картинки (`look_recipe`).
    LookRecipe,
}

impl InputKind {
    /// Все виды входов, каждый ровно один раз. Полноту закрепляет тест
    /// `every_input_kind_is_listed_exactly_once`: он перебирает варианты исчерпывающим `match`.
    pub const ALL: [InputKind; 26] = [
        Self::CameraFrame,
        Self::PowerSample,
        Self::BatteryCurrent,
        Self::ThermalChanged,
        Self::SensorDelivery,
        Self::RecordStart,
        Self::RecordPause,
        Self::RecordResume,
        Self::RecordStop,
        Self::PhotoInRecording,
        Self::MeteringPoint,
        Self::MeteringPointReset,
        Self::ExposureBias,
        Self::ManualExposure,
        Self::WhiteTake,
        Self::WhiteFollow,
        Self::WhiteFollowPause,
        Self::WhiteManual,
        Self::WhiteHeld,
        Self::WhiteAdjust,
        Self::Torch,
        Self::LensIntent,
        Self::ExposureTrackingPause,
        Self::SettingsChange,
        Self::SettingsState,
        Self::LookRecipe,
    ];

    /// Как вид записан в строке журнала. Исчерпывающий `match`: новый вид без имени не соберётся.
    pub const fn wire_name(self) -> InputWireName {
        match self {
            Self::CameraFrame => InputWireName::plain("camera_frame"),
            Self::PowerSample => InputWireName::plain("power_sample"),
            Self::BatteryCurrent => InputWireName::plain("battery_current"),
            Self::ThermalChanged => InputWireName::event("thermal_changed"),
            Self::SensorDelivery => InputWireName::plain("sensor_delivery"),
            Self::RecordStart => InputWireName::action("record_start"),
            Self::RecordPause => InputWireName::action("record_pause"),
            Self::RecordResume => InputWireName::action("record_resume"),
            Self::RecordStop => InputWireName::action("record_stop"),
            Self::PhotoInRecording => InputWireName::action("photo_in_recording"),
            Self::MeteringPoint => InputWireName::action("metering_point"),
            Self::MeteringPointReset => InputWireName::action("metering_point_reset"),
            Self::ExposureBias => InputWireName::action("exposure_bias"),
            Self::ManualExposure => InputWireName::action("manual_exposure"),
            Self::WhiteTake => InputWireName::action("white_take"),
            Self::WhiteFollow => InputWireName::action("white_follow"),
            Self::WhiteFollowPause => InputWireName::action("white_follow_pause"),
            Self::WhiteManual => InputWireName::action("white_manual"),
            Self::WhiteHeld => InputWireName::action("white_held"),
            Self::WhiteAdjust => InputWireName::action("white_adjust"),
            Self::Torch => InputWireName::action("torch"),
            Self::LensIntent => InputWireName::action("lens_intent"),
            Self::ExposureTrackingPause => InputWireName::action("exposure_tracking_pause"),
            Self::SettingsChange => InputWireName::plain("settings_change"),
            Self::SettingsState => InputWireName::plain("settings_state"),
            Self::LookRecipe => InputWireName::plain("look_recipe"),
        }
    }

    /// Вид входа по имени из строки; `None` — строка не входного вида (читатель её пропускает, не разбирая).
    pub fn from_wire(kind: &str, subkind: Option<&str>) -> Option<Self> {
        Self::ALL.into_iter().find(|candidate| {
            let name = candidate.wire_name();
            name.kind == kind && name.subkind == subkind
        })
    }
}
