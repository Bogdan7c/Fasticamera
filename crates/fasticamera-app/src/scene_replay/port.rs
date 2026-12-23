//! Подача действий человека тем же входом, что от экрана.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use app_config::{LeafChangeOutcome, SettingsLeafChange, SettingsStore};
use camera_contract::zoom::LensIntent;
use camera_contract::zoom::LensIntentChannel;
use camera_core::handle::CameraHandle;
use camera_screen::ScreenAction;
use camera_screen::modes::CaptureMode;
use frame_journal::record::{InputKind, InvalidJsonPayload, RawJsonPayload, SettingChangeEntry};
use frame_journal::{JournalSink, RecordOrigin};
use look_contract::{LookIntent, LookRecipe};
use shell_contract::time_source::SharedTimeSource;
use video_contract::RecordingState;

use super::action::{ActionOutcome, HumanAction};
use super::camera_apply::apply_to_camera;
use super::director::RunMode;
use super::screen_remote::{ScreenHandle, ScreenRemote};
use crate::camera_screen_input::InputDelivery;
use crate::camera_screen_source::ModeKind;
use crate::flight_recorder::FlightRecorderLink;
use crate::look_service::LookHandle;

/// Сроки порта прогона. Прогон на ПК, не настройка продукта.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReplayTiming {
    /// Сколько ждать записи журнала от поданного действия, чтобы пометить её происхождением: владелец пишет её на
    /// своём следующем ходу (такт экрана, ответ движка), а не в момент подачи.
    pub(crate) origin_mark_life: Duration,
    /// Предел ожидания начала и конца записи видео по часам прогона.
    pub(crate) record_wait: Duration,
    /// Шаг проверки состояния записи.
    pub(crate) record_poll: Duration,
}

impl Default for ReplayTiming {
    fn default() -> Self {
        Self {
            origin_mark_life: Duration::from_secs(2),
            record_wait: Duration::from_secs(20),
            record_poll: Duration::from_millis(5),
        }
    }
}

/// Владельцы, к которым приходят действия. Собирается один раз вместе с приложением.
pub(crate) struct ReplayParts {
    /// `Err` — причина, по которой камеры в этом приложении нет.
    pub(crate) camera: Result<CameraHandle, String>,
    pub(crate) lens_intents: LensIntentChannel,
    pub(crate) settings: SettingsStore,
    pub(crate) look: LookHandle,
    pub(crate) screen: ScreenRemote,
    pub(crate) recorder: FlightRecorderLink,
    pub(crate) time: SharedTimeSource,
    pub(crate) timing: ReplayTiming,
    /// Действующие правки настроек агента: путь → значение. Сильнее записанных `settings_change` сцены.
    pub(crate) agent_settings: Mutex<BTreeMap<String, serde_json::Value>>,
    /// Режим прогона, выбранный [`super::RunDirector::enter_mode`].
    pub(crate) chosen_mode: Mutex<Option<RunMode>>,
}

/// Порт действий человека. Ручка дёшево клонируется и живёт в любом потоке.
///
/// [`Self::apply`] не ждёт: владелец получает действие сразу, а исполняет на своём ходу (движок камеры — когда
/// разберёт очередь, экран — на следующем такте).
#[derive(Clone)]
pub struct HumanActionPort {
    parts: Arc<ReplayParts>,
}

impl HumanActionPort {
    pub(crate) fn new(parts: Arc<ReplayParts>) -> Self {
        Self { parts }
    }

    /// Подаёт действие. Запись о нём в журнале получает `origin`.
    pub fn apply(&self, origin: RecordOrigin, action: &HumanAction) -> ActionOutcome {
        let mark = || self.mark(action.input_kind(), origin);
        match action {
            HumanAction::MeteringPoint { .. }
            | HumanAction::MeteringPointReset
            | HumanAction::ExposureBias { .. }
            | HumanAction::ManualExposure { .. }
            | HumanAction::WhiteManual { .. }
            | HumanAction::WhiteAdjust { .. }
            | HumanAction::WhiteTake { .. }
            | HumanAction::WhiteFollow { .. }
            | HumanAction::WhiteFollowPause { .. }
            | HumanAction::ExposureTrackingPause { .. }
            | HumanAction::Torch { .. } => match &self.parts.camera {
                Ok(camera) => apply_to_camera(camera, action, mark)
                    .unwrap_or_else(|| ActionOutcome::refused("действие не относится к камере")),
                Err(reason) => ActionOutcome::refused(reason.clone()),
            },
            HumanAction::LensIntent { intent } => {
                mark();
                self.publish_lens_intent(*intent)
            }
            HumanAction::SettingsChange { changes } => self.change_settings(origin, changes),
            HumanAction::LookRecipe { recipe } => self.show_look(origin, recipe),
            HumanAction::RecordStart => self.record_button(origin, action.input_kind(), RecordButton::Start),
            HumanAction::RecordPause => self.record_button(origin, action.input_kind(), RecordButton::Pause),
            HumanAction::RecordResume => self.record_button(origin, action.input_kind(), RecordButton::Resume),
            HumanAction::RecordStop => self.record_button(origin, action.input_kind(), RecordButton::Stop),
            HumanAction::PhotoInRecording => self.record_button(origin, action.input_kind(), RecordButton::Still),
            HumanAction::Unreadable { reason, .. } => ActionOutcome::NotRepeatable { reason: reason.clone() },
        }
    }

    pub(super) fn parts(&self) -> &ReplayParts {
        &self.parts
    }

    fn sink(&self) -> &JournalSink {
        self.parts.recorder.sink()
    }

    fn mark(&self, kind: InputKind, origin: RecordOrigin) {
        self.sink()
            .attribute_next_input(kind, origin, self.parts.timing.origin_mark_life);
    }

    fn publish_lens_intent(&self, intent: LensIntent) -> ActionOutcome {
        if let Err(reason) = &self.parts.camera {
            return ActionOutcome::refused(reason.clone());
        }
        // `NotBoundYet` — не отказ: значение лежит в ящике, движок прочтёт его при привязке.
        let _published = self.parts.lens_intents.publish(intent);
        ActionOutcome::Applied
    }

    fn change_settings(&self, origin: RecordOrigin, changes: &[SettingsLeafChange]) -> ActionOutcome {
        let mut overrides = self.agent_settings();
        let accepted: Vec<SettingsLeafChange> = changes
            .iter()
            .filter(|change| origin == RecordOrigin::Agent || !overrides.contains_key(&change.path))
            .cloned()
            .collect();
        if accepted.is_empty() && !changes.is_empty() {
            return ActionOutcome::refused("настройка перекрыта правкой агента");
        }
        self.mark(InputKind::SettingsChange, origin);
        match self.parts.settings.apply_leaf_changes(&accepted) {
            Ok(LeafChangeOutcome::Applied(_) | LeafChangeOutcome::AlreadyInState) => {}
            Ok(LeafChangeOutcome::Rejected(drift)) => {
                return ActionOutcome::refused(format!("настройки не приняты: {drift:?}"));
            }
            Err(error) => return ActionOutcome::refused(format!("настройки не разобраны: {error}")),
        }
        if origin == RecordOrigin::Agent {
            overrides.extend(accepted.into_iter().map(|change| (change.path, change.value)));
            match declared(&overrides) {
                Ok(entries) => self.sink().declare_agent_settings(entries),
                Err(error) => {
                    return ActionOutcome::refused(format!("правка не переводится в запись журнала: {error}"));
                }
            }
        }
        ActionOutcome::Applied
    }

    fn show_look(&self, origin: RecordOrigin, recipe: &LookRecipe) -> ActionOutcome {
        let screen = match self.screen() {
            Ok(screen) => screen,
            Err(outcome) => return outcome,
        };
        // Библиотека здесь не меняется: вид применяет исполнитель намерений на потоке экрана, там же и тем же ходом
        // он пишет `look_recipe`. Правка отсюда оставляла бы зазор, в котором повтор «начала файла» записал бы уже
        // новый вид как исходный, а записи действия не было бы вовсе. Отказ библиотеки называется сразу.
        if let Err(error) = self.parts.look.check_for_this_run(recipe) {
            return ActionOutcome::refused(format!("вид не принят: {error}"));
        }
        self.mark(InputKind::LookRecipe, origin);
        inject(&screen, ScreenAction::Look(LookIntent::ShowForThisRun(recipe.clone())))
    }

    /// Экран и его служба видео; `Err` — готовый отказ.
    pub(super) fn screen(&self) -> Result<ScreenHandle, ActionOutcome> {
        self.parts
            .screen
            .screen()
            .ok_or_else(|| ActionOutcome::refused("экран камеры не поставлен"))
    }

    /// Кнопки записи: принадлежат экрану (затвор один и тот же для старта и стопа), поэтому идут его входом. Перед
    /// нажатием проверяется состояние записи: затвор переключает, и «старт» по идущей записи остановил бы её.
    fn record_button(&self, origin: RecordOrigin, kind: InputKind, button: RecordButton) -> ActionOutcome {
        let screen = match self.screen() {
            Ok(screen) => screen,
            Err(outcome) => return outcome,
        };
        let Some(video) = &screen.video else {
            return ActionOutcome::refused("службы видеозаписи нет");
        };
        if screen.board.latest().map(|report| report.state.mode) != Some(ModeKind::Video) {
            return ActionOutcome::refused("экран не в режиме видео");
        }
        let state = video.recording_state();
        let fits = match button {
            RecordButton::Start => matches!(state, RecordingState::Idle | RecordingState::Failed(_)),
            RecordButton::Pause => state == RecordingState::Recording,
            RecordButton::Resume => state == RecordingState::Paused,
            RecordButton::Stop | RecordButton::Still => {
                matches!(state, RecordingState::Recording | RecordingState::Paused)
            }
        };
        if !fits {
            return ActionOutcome::refused(format!("состояние записи не подходит: {state:?}"));
        }
        let at = match self.parts.time.monotonic() {
            Ok(at) => at,
            Err(error) => return ActionOutcome::refused(format!("часы не читаются: {error}")),
        };
        self.mark(kind, origin);
        inject(
            &screen,
            match button {
                RecordButton::Start | RecordButton::Stop => ScreenAction::ShutterTapped { at },
                RecordButton::Pause | RecordButton::Resume => ScreenAction::VideoPauseResumeTapped { at },
                RecordButton::Still => ScreenAction::VideoStillShutterTapped { at },
            },
        )
    }

    /// Выбор режима съёмки тем же входом, что тап по меню режимов. Уже выбранный режим не шлётся: повторный тап по
    /// нему открывает меню.
    pub(super) fn select_mode(&self, mode: CaptureMode, shown: ModeKind) -> ActionOutcome {
        let screen = match self.screen() {
            Ok(screen) => screen,
            Err(outcome) => return outcome,
        };
        match screen.board.latest() {
            Some(report) if report.state.mode == shown => ActionOutcome::Applied,
            Some(_) => inject(&screen, ScreenAction::ModeSelected(mode)),
            None => ActionOutcome::refused("экран ещё не нарисовал ни одного кадра"),
        }
    }

    fn agent_settings(&self) -> MutexGuard<'_, BTreeMap<String, serde_json::Value>> {
        self.parts.agent_settings.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug, Clone, Copy)]
enum RecordButton {
    Start,
    Pause,
    Resume,
    Stop,
    Still,
}

fn inject(screen: &ScreenHandle, action: ScreenAction) -> ActionOutcome {
    match screen.injector.inject(action) {
        InputDelivery::Queued => ActionOutcome::Applied,
        InputDelivery::Overflowed => ActionOutcome::refused("очередь входа экрана полна"),
        InputDelivery::ReceiverGone => ActionOutcome::refused("экран снят"),
    }
}

fn declared(overrides: &BTreeMap<String, serde_json::Value>) -> Result<Vec<SettingChangeEntry>, InvalidJsonPayload> {
    overrides
        .iter()
        .map(|(path, value)| {
            Ok(SettingChangeEntry {
                path: path.clone(),
                value: RawJsonPayload::from_serializable(value)?,
            })
        })
        .collect()
}
