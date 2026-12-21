//! Действия (`k = "action"`): то, что сделал человек или система в записи; пишет владелец факта действия.

use serde::{Deserialize, Serialize};

use super::input::{InputClass, InputKind};
use super::label::StaticLabel;
use super::three_a::WhiteResumeRuleRecord;
use super::three_a::numbers;
use super::three_a::{
    FlickerProtectionMode, FollowPause, LockState, ManualValue, NormalizedRect, TorchModeRecord, TransitionKind,
    WhiteAxis,
};

/// Сторона камеры (`first_live_frame.facing`); имена совпадают с `LensFacing` проекта.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CameraFacing {
    Back,
    Front,
    External,
}

/// Жест, которым человек выбрал увеличение (`lens_intent.gesture`): зеркало `ZoomGesture` движка (журнал от домена не
/// зависит). Различие нужно порту: плавный жест тянет значение непрерывно, дискретный — переключает кнопкой.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensIntentGesture {
    /// Кнопка объектива или двойной тап: значение выбрано сразу.
    Discrete,
    /// Щипок или ползунок: значение меняется непрерывно.
    Continuous,
}

/// Спрос экрана на «тёплые» соседние камеры (`lens_intent.standby`): зеркало `StandbyDemand` движка. Это не выбор
/// объектива, но он влияет на движок (кого греть), поэтому входит в намерение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LensStandbyDemand {
    /// Колесо зума открыто или идёт щипок: соседей держать тёплыми.
    KeepNeighbourWarm,
    /// Тёплые камеры не нужны.
    NotNeeded,
}

/// Пауза слежения нашей автоэкспозиции (`exposure_tracking_pause.pause`): зеркало `ExposureTrackingPause` движка.
/// Свой тип, а не `FollowPause`: тот назван по слежению белого, а это другой замок на другом исполнителе.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExposureTrackingPauseRecord {
    /// Автоэкспозиция следит за сценой как обычно.
    Running,
    /// Автоэкспозиция стоит: выдержка и ISO заморожены, пока человек держит открытым раздел калибровки.
    Paused,
}

/// Действия. Вложенный тег — поле `action`. `boundary_ns` — граница действия на шкале времени сенсора, если известна.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ActionRecord {
    RecordStart {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    RecordPause {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    RecordResume {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    RecordStop {
        #[serde(skip_serializing_if = "Option::is_none")]
        boundary_ns: Option<i64>,
    },
    PhotoInRecording,
    /// Новый коэффициент зума; значение обязано быть конечным числом (иначе JSON запишет `null`).
    Zoom {
        ratio: f32,
    },
    /// Смена объектива: метка роли или идентификатора камеры, которую задаёт продюсер.
    LensSwitched {
        camera: StaticLabel,
    },
    CameraStreamInactive,
    /// Приложение попросило собрать поток камеры заново при том же режиме (тумблер «RAW Scene» меняет способ чтения
    /// кадров), и движок просьбу принял: пауза в кадрах рядом с этой записью объяснена.
    CameraStreamRestart,
    FirstLiveFrame {
        facing: CameraFacing,
    },
    /// Тап: человек поставил точку замера и фокуса (сессия 05). `request` — номер тапа, по нему связаны записи слоёв
    /// `exposure` и `focus`; `rect` — область точки `[x, y, ширина, высота]` в долях кадра.
    MeteringPoint {
        request: u64,
        #[serde(serialize_with = "numbers::array::serialize")]
        rect: NormalizedRect,
        lock: LockState,
    },
    /// Точка замера сброшена человеком: замер и фокус снова по всему кадру.
    MeteringPointReset,
    /// Компенсация экспозиции, EV.
    ExposureBias {
        ev: f32,
    },
    /// Ручные ISO и выдержка (значение или «авто» у каждого). `focus` пишется, только если команда меняла и фокус.
    ManualExposure {
        iso: ManualValue<u32>,
        shutter_ns: ManualValue<i64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        focus: Option<ManualValue<f32>>,
    },
    /// Белое взято у источника (`phone`).
    WhiteTake {
        source: StaticLabel,
        transition: TransitionKind,
    },
    /// Включено слежение за белым по источнику.
    WhiteFollow {
        source: StaticLabel,
    },
    /// Выбрана скорость слежения за белым, мс.
    WhiteFollowSpeed {
        speed_ms: u32,
    },
    /// Слежение за белым поставлено на паузу или снято с неё.
    WhiteFollowPause {
        pause: FollowPause,
    },
    /// Белое задано руками (температура и оттенок).
    WhiteManual {
        kelvin: f64,
        duv: f64,
        transition: TransitionKind,
    },
    /// Белое поправлено по одной оси.
    WhiteAdjust {
        axis: WhiteAxis,
        value: f64,
        transition: TransitionKind,
    },
    /// Выбрано правило возобновления белого при возврате в приложение.
    WhiteResumeRule {
        rule: WhiteResumeRuleRecord,
    },
    /// Выбрана защита от мерцания.
    FlickerProtection {
        mode: FlickerProtectionMode,
    },
    /// Выбран период замера автоматики экспозиции: статистика раз в `frames` кадров.
    MeteringPeriod {
        frames: u32,
    },
    /// Выбран режим фонарика видео. Фонарик меняет свет сцены, поэтому скачок яркости рядом с этим действием —
    /// объяснённый (инструмент называет его причиной).
    Torch {
        mode: TorchModeRecord,
    },
    /// Фонарик в режиме «Auto» сам решил при старте записи, гореть ли ему (`lit`). Это решение системы, а не
    /// человека, но свет сцены оно меняет так же, поэтому пишется действием рядом с `torch`.
    TorchAutoLatched {
        lit: bool,
    },
    /// Намерение объектива в том виде, как его получил движок (sim-05, E43): какая сторона, какое увеличение и каким
    /// жестом. Применённое значение (`zoom`) и смена объектива (`lens_switched`) — решения, а это — вход. Привязку к
    /// кадру и причину записи несёт обёртка [`super::AnchoredAction`].
    LensIntent {
        facing: CameraFacing,
        ratio: f32,
        gesture: LensIntentGesture,
        /// Спрос экрана на тёплые соседние камеры; нет — писатель его не называл (записи до этого поля).
        #[serde(skip_serializing_if = "Option::is_none")]
        standby: Option<LensStandbyDemand>,
    },
    /// Удерживаемое белое, повторённое в начале файла журнала (только `cause = journal_file_start`): значение, которое
    /// движок держит сейчас, взятое у источника `source`. Это ЗНАЧЕНИЕ состояния, а не просьба: «взять белое у
    /// источника» водитель порта переиграл бы как «возьми сейчас» и взял бы белое с другого кадра. Авторитетный
    /// источник удерживаемого белого на старте сцены — `config-white.json` (FR86); эта запись — то же значение для обычной
    /// видеозаписи и для сверки. Ручное белое повторяется как `white_manual`, слежение — как `white_follow`.
    WhiteHeld {
        source: StaticLabel,
        kelvin: f64,
        duv: f64,
    },
    /// Человек поставил слежение нашей автоэкспозиции на паузу или снял её (экран камеры шлёт паузу, пока открыт раздел
    /// калибровки). Пауза замораживает решения автоэкспозиции, поэтому порту она нужна как вход. Кадр и причину записи
    /// несёт обёртка [`super::AnchoredAction`].
    ExposureTrackingPause {
        pause: ExposureTrackingPauseRecord,
    },
}

impl ActionRecord {
    /// Имя действия, как оно записано в поле `action`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::RecordStart { .. } => "record_start",
            Self::RecordPause { .. } => "record_pause",
            Self::RecordResume { .. } => "record_resume",
            Self::RecordStop { .. } => "record_stop",
            Self::PhotoInRecording => "photo_in_recording",
            Self::Zoom { .. } => "zoom",
            Self::LensSwitched { .. } => "lens_switched",
            Self::CameraStreamInactive => "camera_stream_inactive",
            Self::CameraStreamRestart => "camera_stream_restart",
            Self::FirstLiveFrame { .. } => "first_live_frame",
            Self::MeteringPoint { .. } => "metering_point",
            Self::MeteringPointReset => "metering_point_reset",
            Self::ExposureBias { .. } => "exposure_bias",
            Self::ManualExposure { .. } => "manual_exposure",
            Self::WhiteTake { .. } => "white_take",
            Self::WhiteFollow { .. } => "white_follow",
            Self::WhiteFollowSpeed { .. } => "white_follow_speed",
            Self::WhiteFollowPause { .. } => "white_follow_pause",
            Self::WhiteManual { .. } => "white_manual",
            Self::WhiteAdjust { .. } => "white_adjust",
            Self::WhiteResumeRule { .. } => "white_resume_rule",
            Self::FlickerProtection { .. } => "flicker_protection",
            Self::MeteringPeriod { .. } => "metering_period",
            Self::Torch { .. } => "torch",
            Self::TorchAutoLatched { .. } => "torch_auto_latched",
            Self::LensIntent { .. } => "lens_intent",
            Self::WhiteHeld { .. } => "white_held",
            Self::ExposureTrackingPause { .. } => "exposure_tracking_pause",
        }
    }

    /// Вход это или нет (E133). Исчерпывающий `match` без `_ =>`: новое действие не соберётся, пока ему не сказали.
    ///
    /// Граница проведена по владельцу решения. Действие человека, принятое движком камеры, — вход. Применённое значение
    /// (`zoom`), смена объектива и состояние потока — решения или наблюдения системы. `flicker_protection`,
    /// `metering_period`, `white_follow_speed` и `white_resume_rule` приходят из слоя настроек приложения (`SettingChange`), а не от пальца
    /// на экране камеры: входом будет запись `settings_change`/`settings_state`, а эти — её следствие.
    pub fn input_class(&self) -> InputClass {
        match self {
            Self::RecordStart { .. } => InputClass::Input(InputKind::RecordStart),
            Self::RecordPause { .. } => InputClass::Input(InputKind::RecordPause),
            Self::RecordResume { .. } => InputClass::Input(InputKind::RecordResume),
            Self::RecordStop { .. } => InputClass::Input(InputKind::RecordStop),
            Self::PhotoInRecording => InputClass::Input(InputKind::PhotoInRecording),
            Self::MeteringPoint { .. } => InputClass::Input(InputKind::MeteringPoint),
            Self::MeteringPointReset => InputClass::Input(InputKind::MeteringPointReset),
            Self::ExposureBias { .. } => InputClass::Input(InputKind::ExposureBias),
            Self::ManualExposure { .. } => InputClass::Input(InputKind::ManualExposure),
            Self::WhiteTake { .. } => InputClass::Input(InputKind::WhiteTake),
            Self::WhiteFollow { .. } => InputClass::Input(InputKind::WhiteFollow),
            Self::WhiteFollowPause { .. } => InputClass::Input(InputKind::WhiteFollowPause),
            Self::WhiteManual { .. } => InputClass::Input(InputKind::WhiteManual),
            Self::WhiteAdjust { .. } => InputClass::Input(InputKind::WhiteAdjust),
            Self::Torch { .. } => InputClass::Input(InputKind::Torch),
            Self::LensIntent { .. } => InputClass::Input(InputKind::LensIntent),
            Self::ExposureTrackingPause { .. } => InputClass::Input(InputKind::ExposureTrackingPause),
            Self::WhiteHeld { .. } => InputClass::Input(InputKind::WhiteHeld),
            // Применённое значение зума — решение движка (намерение — `lens_intent`).
            Self::Zoom { .. } => InputClass::NotInput,
            Self::LensSwitched { .. } => InputClass::NotInput,
            Self::CameraStreamInactive => InputClass::NotInput,
            Self::CameraStreamRestart => InputClass::NotInput,
            Self::FirstLiveFrame { .. } => InputClass::NotInput,
            // Настройки: вход — `settings_change`/`settings_state`, эти три — их следствие.
            Self::WhiteResumeRule { .. } => InputClass::NotInput,
            Self::FlickerProtection { .. } => InputClass::NotInput,
            Self::MeteringPeriod { .. } => InputClass::NotInput,
            // Скорость слежения за белым выбирают только настройки (`white.follow_speed`): вход — `settings_change`.
            Self::WhiteFollowSpeed { .. } => InputClass::NotInput,
            // Решение системы при старте записи.
            Self::TorchAutoLatched { .. } => InputClass::NotInput,
        }
    }
}
