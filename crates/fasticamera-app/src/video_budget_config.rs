//! План сценария `video-budget` (сессия video 11a): одна запись заданной длины через НАСТОЯЩИЙ экран `VIDEO`
//! с отчётом времени по стадиям и честным счётом потерь (`camera.scenarios.video_budget`).
//!
//! План приходит одной строкой JSON из параметра запуска `video_budget_plan` (`--video-budget-plan` в
//! `scripts/device-smoke.sh`) и проверяется при старте процесса: ошибка называет поле, опечатка в имени поля
//! отвергается (`deny_unknown_fields`). Все значения по умолчанию — «4K · 60 · SDR, стабилизация `Standard`,
//! 60 секунд без действий, только измерение».
//!
//! Модуль владеет ТОЛЬКО формой плана и его проверкой; как сценарий исполняет план — `scenario/camera/video_budget*`.

use std::time::Duration;

use render_loop::viewfinder::{GpuWorkSuppression, SuppressibleGpuWork};
use serde::{Deserialize, Serialize};
use video_contract::{
    StabilizationMode, StabilizationUnavailable, VideoColorProfile, VideoFps, VideoResolution,
    stabilization_availability,
};

/// Короче записи нет смысла: у сводок p95/p99 должно набраться хотя бы ~100 кадров при 60 к/с.
pub const MIN_DURATION_MS: u64 = 2_000;
/// Запись с действиями (пауза, фото, зум, переворот): каждому действию нужно время «до» и «после» него.
pub const MIN_DURATION_WITH_ACTIONS_MS: u64 = 6_000;
/// Сколько записи нужно на каждое действие управления кадром, мс: открыть карточку, подать значение, дождаться
/// подтверждения движком, закрыть карточку. Запись с такими действиями не короче `(действий + 1) × это`: расписание
/// делит запись равными долями, и действие, не уложившееся в свою долю, сдвигает остальные.
pub const MIN_MS_PER_CONTROL_ACTION: u64 = 3_000;
/// Дольше десяти минут одна запись — уже испытание на нагрев (оно живёт в сессии 13), а не замер бюджета кадра.
pub const MAX_DURATION_MS: u64 = 600_000;
/// Дольше минуты ждать перед нажатием `Record` незачем: пауза нужна, чтобы стабилизатор прожил дольше предыстории журнала
/// (2 с), а не чтобы греть телефон до записи.
pub const MAX_PRE_RECORD_MS: i64 = 60_000;
/// Пауза между последним действием «до записи» и нажатием `Record` не короче этого, мс: дольше предыстории журнала
/// (2 с), чтобы состояние, оставленное действиями, попало в файл как состояние в силе (sim-05), а не как свежее
/// действие предыстории. Она же умолчание.
pub const MIN_BEFORE_RECORDING_SETTLE_MS: u64 = 3_000;
/// Решение владельца (10.12.2026): бюджет GPU на кадр — 70% периода кадра.
pub const DEFAULT_GPU_BUDGET_FRACTION: f64 = 0.70;

/// Размер кадра файла в плане (имена как на плашке формата).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum BudgetResolution {
    #[serde(rename = "720p")]
    P720,
    #[serde(rename = "1080p")]
    P1080,
    #[default]
    #[serde(rename = "4k")]
    Uhd4K,
}

impl BudgetResolution {
    /// Разрешение в терминах контракта видео.
    pub const fn to_contract(self) -> VideoResolution {
        match self {
            Self::P720 => VideoResolution::P720,
            Self::P1080 => VideoResolution::P1080,
            Self::Uhd4K => VideoResolution::Uhd4K,
        }
    }
}

/// Частота файла в плане: только числа, которые предлагает поповер формата (`24 | 30 | 50 | 60`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(try_from = "u32", into = "u32")]
pub enum BudgetFps {
    Fps24,
    Fps30,
    Fps50,
    #[default]
    Fps60,
}

impl BudgetFps {
    /// Частота в терминах контракта видео.
    pub const fn to_contract(self) -> VideoFps {
        match self {
            Self::Fps24 => VideoFps::Fps24,
            Self::Fps30 => VideoFps::Fps30,
            Self::Fps50 => VideoFps::Fps50,
            Self::Fps60 => VideoFps::Fps60,
        }
    }
}

impl From<BudgetFps> for u32 {
    fn from(fps: BudgetFps) -> Self {
        fps.to_contract().as_u32()
    }
}

impl TryFrom<u32> for BudgetFps {
    type Error = String;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            24 => Ok(Self::Fps24),
            30 => Ok(Self::Fps30),
            50 => Ok(Self::Fps50),
            60 => Ok(Self::Fps60),
            other => Err(format!("fps = {other}: допустимы 24, 30, 50 и 60")),
        }
    }
}

/// Цвет файла в плане (имена из настроек видео: `SDR`, `HLG` (HDR 10-bit), `LOG`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetColor {
    #[default]
    Sdr,
    Hlg,
    Log,
}

impl BudgetColor {
    /// Цветовой профиль контракта видео.
    pub const fn to_contract(self) -> VideoColorProfile {
        match self {
            Self::Sdr => VideoColorProfile::Sdr8Rec709,
            Self::Hlg => VideoColorProfile::Hdr10Hlg,
            Self::Log => VideoColorProfile::LogAcescct,
        }
    }
}

/// Режим стабилизации в плане.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetStabilization {
    Off,
    #[default]
    Standard,
    Action,
    Horizon,
}

impl BudgetStabilization {
    /// Режим в терминах контракта видео.
    pub const fn to_contract(self) -> StabilizationMode {
        match self {
            Self::Off => StabilizationMode::Off,
            Self::Standard => StabilizationMode::Standard,
            Self::Action => StabilizationMode::Action,
            Self::Horizon => StabilizationMode::Horizon,
        }
    }
}

/// Что делать во время записи. Каждое действие выполняется ровно один раз; моменты распределяются по длительности
/// сами (см. `BudgetSchedule`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetAction {
    /// Пауза и продолжение.
    PauseResume,
    /// Фото из записи.
    Still,
    /// Зум до кнопки `2×`.
    Zoom,
    /// Переворот на фронталку и обратно.
    FlipFront,
    /// Тапом на сверхширик (`.6`) и обратно: камера закрывается и открывается, поток кончается (sim-04c).
    LensTap,
    /// Щипком на сверхширик и обратно: соседняя камера прогрета, обмен без остановки потока (sim-04c).
    LensPinch,
    /// Тап по центру кадра: точка замера и фокуса (сессия 05 плана `flight-recorder`, FR41).
    MeteringTap,
    /// Долгий тап по точке замера: блокировка AE/AF. Подтверждается состоянием движка `Locked`.
    LockHold,
    /// Тап в другое место кадра после блокировки: блокировка снимается (пара к `lock_hold`).
    LockRelease,
    /// Сдвиг компенсации экспозиции на `+1 EV` жестом «солнца».
    EvShift,
    /// Возврат компенсации экспозиции в `0` (пара к `ev_shift`).
    EvReset,
    /// Ручные выдержка и ISO с карточки ручной экспозиции.
    ManualExposure,
    /// Возврат выдержки и ISO в авто долгим нажатием на кнопку ручной экспозиции (пара к `manual_exposure`).
    AutoExposure,
    /// Белое «взять у телефона» долгим нажатием на кнопку белого.
    WhitePhone,
    /// Белое «Auto» (слежение за телефоном) с карточки белого.
    WhiteAuto,
    /// Ручное белое: кнопка света с карточки белого.
    WhiteManual,
}

impl BudgetAction {
    /// Действие управления кадром (3A): подаётся действием экрана и подтверждается состоянием ДВИЖКА, а не экрана.
    /// Прежние четыре действия (пауза, фото, зум, переворот) подтверждаются экраном и рендером.
    pub const fn is_camera_control(self) -> bool {
        match self {
            Self::PauseResume | Self::Still | Self::Zoom | Self::FlipFront | Self::LensTap | Self::LensPinch => false,
            Self::MeteringTap
            | Self::LockHold
            | Self::LockRelease
            | Self::EvShift
            | Self::EvReset
            | Self::ManualExposure
            | Self::AutoExposure
            | Self::WhitePhone
            | Self::WhiteAuto
            | Self::WhiteManual => true,
        }
    }

    /// Действие, без которого это действие не имеет смысла: оно должно стоять в плане РАНЬШЕ (пары «поставить —
    /// снять»). `None` — самостоятельное действие.
    pub const fn requires_earlier(self) -> Option<Self> {
        match self {
            Self::LockRelease => Some(Self::LockHold),
            Self::EvReset => Some(Self::EvShift),
            Self::AutoExposure => Some(Self::ManualExposure),
            Self::PauseResume
            | Self::Still
            | Self::Zoom
            | Self::FlipFront
            | Self::LensTap
            | Self::LensPinch
            | Self::MeteringTap
            | Self::LockHold
            | Self::EvShift
            | Self::ManualExposure
            | Self::WhitePhone
            | Self::WhiteAuto
            | Self::WhiteManual => None,
        }
    }
}

/// Что делать с экраном камеры на время сценария.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetCameraScreen {
    /// Экран работает (единственный вариант, который сценарий исполняет).
    #[default]
    KeepRunning,
    /// Экран снят на время сценария: ПРИНЯТЬ ЭТО НЕЛЬЗЯ, см. [`VideoBudgetPlanError::CameraScreenSuspended`].
    Suspended,
}

/// Строгость приёмки: что считать провалом сценария.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BudgetAcceptance {
    /// Только измерить: провал лишь на жёстких ошибках (не взвелось, файл не сохранён, запись оборвалась).
    #[default]
    MeasureOnly,
    /// Превышение бюджета GPU, любая потеря кадра и неудавшееся подавление работ — нарушения.
    Enforce,
}

/// Полная секция `camera.scenarios.video_budget`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoBudgetPlan {
    pub resolution: BudgetResolution,
    pub fps: BudgetFps,
    pub color: BudgetColor,
    pub stabilization: BudgetStabilization,
    /// Длина записи по часам телефона, мс.
    pub duration_ms: u64,
    /// Пауза перед нажатием `Record`, мс: от момента, когда видеопуть взведён под план (стабилизатор уже работает), до
    /// нажатия. Нужна, чтобы журнал начинался посреди жизни стабилизатора (предыстория журнала всего 2 с). `0` —
    /// нажимать сразу. Число знаковое только ради отказа с ИМЕНЕМ поля: отрицательное значение serde отвергло бы без
    /// имени поля, а `validate` называет его.
    pub pre_record_ms: i64,
    /// Действия во время записи (пусто — просто запись).
    pub actions: Vec<BudgetAction>,
    /// Действия ДО нажатия `Record` (sim-05): из того же словаря, выполняются и подтверждаются до записи, потом пауза
    /// [`Self::before_recording_settle_ms`]. Так проверяется «состояние, выставленное задолго до старта, есть в начале
    /// файла». Пауза и фото (`pause_resume`, `still`) без записи бессмысленны и отвергаются.
    pub actions_before_recording: Vec<BudgetAction>,
    /// Пауза после последнего действия «до записи» перед нажатием `Record`, мс (не меньше
    /// [`MIN_BEFORE_RECORDING_SETTLE_MS`]). Без таких действий не используется.
    pub before_recording_settle_ms: u64,
    /// Включить `Dual-Cam` (PiP) перед записью.
    pub dual_cam: bool,
    pub camera_screen: BudgetCameraScreen,
    /// Работы GPU, которые сценарий подавляет командой перед записью (те же имена, что в
    /// `render.video_path_ab.initial_gpu_work_suppression`).
    pub gpu_work_suppression: Vec<SuppressibleGpuWork>,
    /// Доля периода кадра, отведённая бюджету GPU (решение владельца 10.12: 0,70).
    pub gpu_budget_fraction: f64,
    pub acceptance: BudgetAcceptance,
}

impl Default for VideoBudgetPlan {
    fn default() -> Self {
        Self {
            resolution: BudgetResolution::default(),
            fps: BudgetFps::default(),
            color: BudgetColor::default(),
            stabilization: BudgetStabilization::default(),
            duration_ms: 60_000,
            pre_record_ms: 0,
            actions: Vec::new(),
            actions_before_recording: Vec::new(),
            before_recording_settle_ms: MIN_BEFORE_RECORDING_SETTLE_MS,
            dual_cam: false,
            camera_screen: BudgetCameraScreen::default(),
            gpu_work_suppression: Vec::new(),
            gpu_budget_fraction: DEFAULT_GPU_BUDGET_FRACTION,
            acceptance: BudgetAcceptance::default(),
        }
    }
}

/// Что не так в плане `video_budget`. Каждая ошибка называет поле.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum VideoBudgetPlanError {
    #[error("video_budget.duration_ms = {value}: нужно от {MIN_DURATION_MS} до {MAX_DURATION_MS}")]
    DurationOutOfRange { value: u64 },
    #[error("video_budget.pre_record_ms = {value}: нужно от 0 до {MAX_PRE_RECORD_MS}")]
    PreRecordOutOfRange { value: i64 },
    #[error(
        "video_budget.duration_ms = {value} при {actions} действиях: с действиями нужно не меньше {MIN_DURATION_WITH_ACTIONS_MS} мс (каждому действию нужно время до и после него)"
    )]
    DurationTooShortForActions { value: u64, actions: usize },
    #[error("video_budget.actions: действие {action:?} указано дважды (каждое выполняется один раз)")]
    DuplicateAction { action: BudgetAction },
    #[error(
        "video_budget.duration_ms = {value} при {actions} действиях, среди которых есть управление кадром: нужно не меньше {required} мс ({MIN_MS_PER_CONTROL_ACTION} мс на действие и доля до первого)"
    )]
    DurationTooShortForControlActions { value: u64, actions: usize, required: u64 },
    #[error(
        "video_budget.actions: действие {action:?} стоит раньше {requires:?} или без него (сначала ставят, потом снимают)"
    )]
    ActionWithoutEarlierPair {
        action: BudgetAction,
        requires: BudgetAction,
    },
    #[error(
        "video_budget.actions: {action:?} между lock_hold и lock_release: тап по кадру снимает блокировку (lock_release \
         стал бы подтверждением без действия), а слежение за белым под блокировкой заморожено"
    )]
    ActionWhileLocked { action: BudgetAction },
    #[error(
        "video_budget.actions: ev_shift между manual_exposure и auto_exposure: при полностью ручной экспозиции сдвиг EV игнорируется, подтвердить его нечем"
    )]
    EvShiftWhileFullyManual,
    #[error(
        "video_budget.actions_before_recording: действие {action:?} указано дважды или уже есть в actions (каждое выполняется один раз)"
    )]
    DuplicateActionBeforeRecording { action: BudgetAction },
    #[error(
        "video_budget.actions_before_recording: действие {action:?} требует идущей записи (пауза и фото без записи не бывают). Поставьте его в actions"
    )]
    ActionNeedsRecording { action: BudgetAction },
    #[error(
        "video_budget.before_recording_settle_ms = {value}: нужно от {MIN_BEFORE_RECORDING_SETTLE_MS} до {MAX_PRE_RECORD_MS} мс (дольше предыстории журнала в 2 с)"
    )]
    BeforeRecordingSettleOutOfRange { value: u64 },
    #[error("video_budget.gpu_budget_fraction = {value}: нужно число больше 0 и не больше 1")]
    GpuBudgetFractionOutOfRange { value: f64 },
    #[error(
        "video_budget.camera_screen = \"suspended\": экран камеры снимать нельзя. Взвод видеопути, нажатия Record и Stop и \
         наблюдение «показывает живую картинку» идут только через экран, без него запись нечем начать. Ступень «без источника \
         UI» получается так: gpu_work_suppression = [\"ui_overlay_drawing\"] (UI не рисуется, экран работает) или \
         сценарий video-probe (запись без экрана совсем)"
    )]
    CameraScreenSuspended,
    #[error(
        "video_budget.gpu_work_suppression содержит \"screen_presentation\", а actions не пуст: пока показ экрана подавлен, \
         экран не принимает нажатия, и пауза, фото, зум и переворот не дойдут. Уберите одно из двух"
    )]
    ScreenPresentationWithActions,
    /// Правило владельца 10.12.2026: `Horizon` в 4K доступен только до 30 к/с. Сценарий нажимает строки настоящих
    /// страниц, а страница такую строку не предлагает, поэтому подменять режим молча нельзя: план отвергается.
    #[error(
        "video_budget.stabilization = \"horizon\" при resolution = {resolution:?} и fps = {fps:?}: {reason:?}. Horizon в 4K \
         доступен только до 30 к/с. Выберите fps = 24 или 30, либо resolution = \"1080p\"/\"720p\", либо другую стабилизацию"
    )]
    StabilizationUnavailableForFormat {
        resolution: VideoResolution,
        fps: VideoFps,
        reason: StabilizationUnavailable,
    },
}

impl VideoBudgetPlan {
    /// Проверяет план; первая найденная ошибка называет поле.
    pub fn validate(&self) -> Result<(), VideoBudgetPlanError> {
        if !(MIN_DURATION_MS..=MAX_DURATION_MS).contains(&self.duration_ms) {
            return Err(VideoBudgetPlanError::DurationOutOfRange {
                value: self.duration_ms,
            });
        }
        if !(0..=MAX_PRE_RECORD_MS).contains(&self.pre_record_ms) {
            return Err(VideoBudgetPlanError::PreRecordOutOfRange {
                value: self.pre_record_ms,
            });
        }
        if !self.actions.is_empty() && self.duration_ms < MIN_DURATION_WITH_ACTIONS_MS {
            return Err(VideoBudgetPlanError::DurationTooShortForActions {
                value: self.duration_ms,
                actions: self.actions.len(),
            });
        }
        for (index, action) in self.actions.iter().enumerate() {
            if self.actions[..index].contains(action) {
                return Err(VideoBudgetPlanError::DuplicateAction { action: *action });
            }
        }
        self.validate_control_actions()?;
        self.validate_before_recording()?;
        let fraction = self.gpu_budget_fraction;
        if !(fraction.is_finite() && fraction > 0.0 && fraction <= 1.0) {
            return Err(VideoBudgetPlanError::GpuBudgetFractionOutOfRange { value: fraction });
        }
        if self.camera_screen == BudgetCameraScreen::Suspended {
            return Err(VideoBudgetPlanError::CameraScreenSuspended);
        }
        if self.suppresses_screen_presentation() && !self.actions.is_empty() {
            return Err(VideoBudgetPlanError::ScreenPresentationWithActions);
        }
        // Формат и режим стабилизации плана обязаны быть совместимы по общему правилу видео (`video-contract`).
        let resolution = self.resolution.to_contract();
        let fps = self.fps.to_contract();
        if let Some(reason) =
            stabilization_availability(self.stabilization.to_contract(), resolution, fps).unavailable_reason()
        {
            return Err(VideoBudgetPlanError::StabilizationUnavailableForFormat {
                resolution,
                fps,
                reason,
            });
        }
        Ok(())
    }

    /// Проверка действий управления кадром: хватает ли записи, стоят ли парные действия в нужном порядке и не лежит
    /// ли сдвиг EV в окне полностью ручной экспозиции.
    fn validate_control_actions(&self) -> Result<(), VideoBudgetPlanError> {
        if !self.actions.iter().any(|action| action.is_camera_control()) {
            return Ok(());
        }
        let slots = u64::try_from(self.actions.len() + 1).unwrap_or(u64::MAX);
        let required = slots.saturating_mul(MIN_MS_PER_CONTROL_ACTION);
        if self.duration_ms < required {
            return Err(VideoBudgetPlanError::DurationTooShortForControlActions {
                value: self.duration_ms,
                actions: self.actions.len(),
                required,
            });
        }
        validate_action_order(&self.actions)
    }

    /// Проверка действий «до записи»: без паузы и фото, без повторов и пересечений с `actions`, пары в порядке,
    /// пауза после них не короче предыстории журнала. Длительность записи тут ни при чём: действия идут до неё.
    fn validate_before_recording(&self) -> Result<(), VideoBudgetPlanError> {
        for (index, action) in self.actions_before_recording.iter().enumerate() {
            match action {
                BudgetAction::PauseResume | BudgetAction::Still => {
                    return Err(VideoBudgetPlanError::ActionNeedsRecording { action: *action });
                }
                BudgetAction::Zoom
                | BudgetAction::FlipFront
                | BudgetAction::LensTap
                | BudgetAction::LensPinch
                | BudgetAction::MeteringTap
                | BudgetAction::LockHold
                | BudgetAction::LockRelease
                | BudgetAction::EvShift
                | BudgetAction::EvReset
                | BudgetAction::ManualExposure
                | BudgetAction::AutoExposure
                | BudgetAction::WhitePhone
                | BudgetAction::WhiteAuto
                | BudgetAction::WhiteManual => {}
            }
            if self.actions_before_recording[..index].contains(action) || self.actions.contains(action) {
                return Err(VideoBudgetPlanError::DuplicateActionBeforeRecording { action: *action });
            }
        }
        if self.actions_before_recording.is_empty() {
            return Ok(());
        }
        validate_action_order(&self.actions_before_recording)?;
        if !(MIN_BEFORE_RECORDING_SETTLE_MS..=MAX_PRE_RECORD_MS.unsigned_abs())
            .contains(&self.before_recording_settle_ms)
        {
            return Err(VideoBudgetPlanError::BeforeRecordingSettleOutOfRange {
                value: self.before_recording_settle_ms,
            });
        }
        Ok(())
    }

    /// Длина записи.
    pub fn duration(&self) -> Duration {
        Duration::from_millis(self.duration_ms)
    }

    /// Пауза после действий «до записи» перед нажатием `Record`.
    pub fn before_recording_settle(&self) -> Duration {
        Duration::from_millis(self.before_recording_settle_ms)
    }

    /// Пауза перед нажатием `Record` (после `validate` значение неотрицательное).
    pub fn pre_record(&self) -> Duration {
        Duration::from_millis(u64::try_from(self.pre_record_ms).unwrap_or(0))
    }

    /// Подавлен ли планом показ экрана (`screen_presentation`).
    pub fn suppresses_screen_presentation(&self) -> bool {
        self.gpu_work_suppression
            .contains(&SuppressibleGpuWork::ScreenPresentation)
    }

    /// Маска подавления целиком (всё, что просит план).
    pub fn suppression_mask(&self) -> GpuWorkSuppression {
        self.gpu_work_suppression
            .iter()
            .fold(GpuWorkSuppression::NONE, |mask, work| mask.suppressing(*work))
    }

    /// Маска без показа экрана: её можно включать ДО записи, потому что экран при ней по-прежнему принимает нажатия
    /// (источник UI получает `produce_frame` на каждом показанном кадре). Показ экрана включается только внутри
    /// записи и снимается перед стопом (см. `video_budget_record`).
    pub fn suppression_mask_with_screen_alive(&self) -> GpuWorkSuppression {
        self.gpu_work_suppression
            .iter()
            .filter(|work| **work != SuppressibleGpuWork::ScreenPresentation)
            .fold(GpuWorkSuppression::NONE, |mask, work| mask.suppressing(*work))
    }
}

/// Порядок действий в одной последовательности: парные действия стоят после своей пары, блокировка и ручная
/// экспозиция не ломают соседние действия (правила те же для действий во время записи и до неё).
fn validate_action_order(actions: &[BudgetAction]) -> Result<(), VideoBudgetPlanError> {
    let position_of = |wanted: BudgetAction| actions.iter().position(|action| *action == wanted);
    for (index, action) in actions.iter().enumerate() {
        let Some(requires) = action.requires_earlier() else {
            continue;
        };
        if !position_of(requires).is_some_and(|earlier| earlier < index) {
            return Err(VideoBudgetPlanError::ActionWithoutEarlierPair {
                action: *action,
                requires,
            });
        }
    }
    if let Some(lock) = position_of(BudgetAction::LockHold) {
        let release = position_of(BudgetAction::LockRelease).unwrap_or(usize::MAX);
        let broken_by_lock = [
            BudgetAction::MeteringTap,
            BudgetAction::EvShift,
            BudgetAction::EvReset,
            BudgetAction::WhiteAuto,
        ];
        for action in broken_by_lock {
            if position_of(action).is_some_and(|index| lock < index && index < release) {
                return Err(VideoBudgetPlanError::ActionWhileLocked { action });
            }
        }
    }
    if let (Some(manual), Some(shift)) = (
        position_of(BudgetAction::ManualExposure),
        position_of(BudgetAction::EvShift),
    ) {
        let back_to_auto = position_of(BudgetAction::AutoExposure).unwrap_or(usize::MAX);
        if manual < shift && shift < back_to_auto {
            return Err(VideoBudgetPlanError::EvShiftWhileFullyManual);
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "video_budget_config_tests.rs"]
mod tests;
