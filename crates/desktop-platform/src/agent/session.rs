//! Исполнение команд агента: мышь, клавиши и снимок через то же управление настольной сборкой, что у окна.
//!
//! Агент ведёт мышь, а не «касания в обход»: так команда проверяет тот же путь, по которому нажимает владелец
//! (мышь → касание телефона → маршрутизатор → экран). Длительности нажатий — по часам ПРИЛОЖЕНИЯ: удержание ждёт на
//! потоке агента, а кадры экрана тем временем идут своим тактом (долгое нажатие распознаётся по кадрам, как на
//! телефоне). Команда `wait` — настоящая пауза, для неё часы приложения не нужны.

use std::sync::Arc;
use std::time::{Duration, Instant};

use camera_source::{PaceOutOfRange, PlaybackTransport};
use gpu_vulkan::swapchain::ScreenImage;
use serde_json::{Value, json};
use shell_contract::orientation::DeviceOrientation;
use shell_contract::touch::SurfacePoint;
use shell_contract::turns::Wait;

use super::app_clock::{ClockStands, ensure_running, wait_until};
use super::command::AgentCommand;
use super::report::playback_report;
use crate::app::agent_hooks::AgentHooks;
use crate::app::control::{ControlError, DesktopControl};
use crate::app::prompts::PromptBoard;
use crate::app::scenarios::ScenarioRunError;
use crate::input::keys::{DesktopKey, KeyEdge};
use crate::input::pointer::{ButtonState, PointerInput};
use crate::run_journal::{JournalSnapshot, RunJournal};
use crate::text_input::TextAnswer;
use crate::window_fit::{CursorMapping, CursorPlacement};

/// Сколько держится «короткое» нажатие: заметно меньше порога удержания (500 мс), как быстрый тап пальцем.
const TAP_HOLD: Duration = Duration::from_millis(60);
/// Шаг перетаскивания: кадр экрана 60 Гц — распознаватель видит движение так же плавно, как от пальца.
const DRAG_STEP: Duration = Duration::from_millis(16);
/// Сколько ждать после колеса, чтобы щипок кончился по простою (простой колеса — 150 мс в переводчике мыши).
const WHEEL_SETTLE: Duration = Duration::from_millis(220);
/// Срок снимка экрана: первый кадр после запроса (с запасом на компиляцию пайплайнов на общей видеокарте).
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(10);
/// Срок итога сценария. Минутные замеры (`viewfinder`: 60 с замера плюс подготовка камеры и экрана) укладываются с
/// запасом; сценарии на много минут (прогоны на выносливость) агенту на ПК не нужны и по сроку кончаются отказом.
/// Транспорт обязан ждать ответа дольше этого срока.
pub const SCENARIO_TIMEOUT: Duration = Duration::from_secs(180);

/// Ответ на команду.
#[derive(Debug, Clone)]
pub enum AgentReply {
    /// Выполнено.
    Done,
    /// Снимок экрана (транспорт сохраняет его файлом).
    Snapshot(Arc<ScreenImage>),
    /// Счётчики журнала заглушек.
    Journal(JournalSnapshot),
    /// Ответ данными: пометки, воспроизведение, итог сценария.
    Report(Value),
    /// Сеанс окончен.
    Quit,
}

/// Почему команда не выполнена.
#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// Управление отказало.
    #[error(transparent)]
    Control(#[from] ControlError),
    /// Ответа на ввод текста ждать некому: окно ввода не открыто.
    #[error("окно ввода текста не открыто: отвечать не на что")]
    NoOpenPrompt,
    /// Сеанс собран без приложения: пометок и сценариев у него нет.
    #[error("сеанс не связан с приложением: пометки, воспроизведение и сценарии недоступны")]
    NoApp,
    /// Источника нет или он живой.
    #[error("источник не умеет: перемотки и повтора у него нет")]
    NoTransport,
    /// Сценарий не дал итога.
    #[error(transparent)]
    Scenario(#[from] ScenarioRunError),
    /// Жест не по чему отмерить.
    #[error(transparent)]
    Clock(#[from] ClockStands),
    /// Скорость вне пределов источника.
    #[error(transparent)]
    Pace(#[from] PaceOutOfRange),
    /// Шаг стоп-кадра на стоящих часах ничего не подал бы.
    #[error("время заморожено: шаг стоп-кадра кадр не подаст — step-exact или unfreeze")]
    StillStepWhileFrozen,
}

/// Сеанс агента над запущенной настольной сборкой.
pub struct AgentSession {
    control: Arc<DesktopControl>,
    prompts: PromptBoard,
    journal: RunJournal,
    /// Ручки приложения: пометки, воспроизведение, сценарии.
    app: Option<AgentHooks>,
}

impl AgentSession {
    /// Сеанс над управлением, доской запросов ввода и журналом прогона приложения.
    pub fn new(control: Arc<DesktopControl>, prompts: PromptBoard, journal: RunJournal) -> Self {
        Self {
            control,
            prompts,
            journal,
            app: None,
        }
    }

    /// Сеанс с ручками приложения ([`crate::app::launch::DesktopApp::agent_hooks`]).
    #[must_use]
    pub fn with_hooks(mut self, hooks: AgentHooks) -> Self {
        self.app = Some(hooks);
        self
    }

    /// Выполняет команду.
    pub fn execute(&self, command: &AgentCommand) -> Result<AgentReply, AgentError> {
        match command {
            AgentCommand::Snapshot => Ok(AgentReply::Snapshot(self.control.snapshot(SNAPSHOT_TIMEOUT)?)),
            AgentCommand::Tap(at) => self.hold_at(*at, TAP_HOLD).map(|()| AgentReply::Done),
            AgentCommand::Press { at, hold } => self.hold_at(*at, *hold).map(|()| AgentReply::Done),
            AgentCommand::Drag { from, to, duration } => self.drag(*from, *to, *duration).map(|()| AgentReply::Done),
            AgentCommand::Wheel { at, lines } => self.wheel(*at, *lines).map(|()| AgentReply::Done),
            AgentCommand::VolumeKey { key, hold } => self.volume_key(*key, *hold).map(|()| AgentReply::Done),
            AgentCommand::Orientation(orientation) => self.orientation(*orientation).map(|()| AgentReply::Done),
            AgentCommand::TextEnter(text) => self.answer_text(TextAnswer::Entered(text.clone())),
            AgentCommand::TextCancel => self.answer_text(TextAnswer::Cancelled),
            AgentCommand::Permission(policy) => {
                self.control.set_camera_permission(*policy);
                Ok(AgentReply::Done)
            }
            AgentCommand::Journal => Ok(AgentReply::Journal(self.journal.snapshot())),
            AgentCommand::Wait(duration) => {
                // Живое приложение ждут по настоящим часам, пошаговое — по часам водителя.
                let waiting = Wait::begin_limited(*duration);
                while !waiting.expired() {
                    waiting.pause(*duration);
                }
                Ok(AgentReply::Done)
            }
            AgentCommand::Notices => self.notices(),
            AgentCommand::Playback => Ok(AgentReply::Report(playback_report(&self.transport()?.status()))),
            AgentCommand::Restart => {
                self.transport()?.restart();
                Ok(AgentReply::Done)
            }
            AgentCommand::Repeat(at_end) => {
                self.transport()?.set_end_of_material(*at_end);
                Ok(AgentReply::Done)
            }
            AgentCommand::Pause => {
                self.transport()?.pause();
                Ok(AgentReply::Done)
            }
            AgentCommand::Resume => {
                self.transport()?.resume();
                Ok(AgentReply::Done)
            }
            AgentCommand::StepStill(frames) => {
                let transport = self.transport()?;
                if transport.status().time_frozen {
                    return Err(AgentError::StillStepWhileFrozen);
                }
                transport.step_still(*frames);
                Ok(AgentReply::Done)
            }
            AgentCommand::Speed(pace) => {
                self.transport()?.set_pace(*pace)?;
                Ok(AgentReply::Done)
            }
            AgentCommand::FreezeTime => {
                self.transport()?.freeze_time();
                Ok(AgentReply::Done)
            }
            AgentCommand::UnfreezeTime => {
                self.transport()?.unfreeze_time();
                Ok(AgentReply::Done)
            }
            AgentCommand::StepExact => {
                self.transport()?.step_frozen();
                Ok(AgentReply::Done)
            }
            AgentCommand::Scenario(name) => {
                let run = self.hooks()?.scenarios.run(name, SCENARIO_TIMEOUT)?;
                Ok(AgentReply::Report(
                    json!({ "result": run.report, "stages": run.stages }),
                ))
            }
            AgentCommand::Quit => Ok(AgentReply::Quit),
        }
    }

    fn hooks(&self) -> Result<&AgentHooks, AgentError> {
        self.app.as_ref().ok_or(AgentError::NoApp)
    }

    fn transport(&self) -> Result<&Arc<dyn PlaybackTransport>, AgentError> {
        self.hooks()?.transport.as_ref().ok_or(AgentError::NoTransport)
    }

    fn notices(&self) -> Result<AgentReply, AgentError> {
        let notices = self.hooks()?.notices.snapshot();
        Ok(AgentReply::Report(Value::Array(
            notices
                .iter()
                .map(|notice| json!({ "key": notice.key.as_str(), "kind": notice.kind.name(), "text": notice.text }))
                .collect(),
        )))
    }

    fn move_to(&self, at: SurfacePoint) -> Result<(), AgentError> {
        let mapping = CursorMapping {
            point: at,
            placement: CursorPlacement::Inside,
        };
        Ok(self.control.pointer(PointerInput::Moved(mapping))?)
    }

    fn hold_at(&self, at: SurfacePoint, hold: Duration) -> Result<(), AgentError> {
        self.gesture_start()?;
        self.move_to(at)?;
        self.control.pointer(PointerInput::LeftButton(ButtonState::Pressed))?;
        self.wait_in_gesture(self.control.time().instant() + hold)?;
        self.control.pointer(PointerInput::LeftButton(ButtonState::Released))?;
        Ok(())
    }

    fn drag(&self, from: SurfacePoint, to: SurfacePoint, duration: Duration) -> Result<(), AgentError> {
        self.gesture_start()?;
        self.move_to(from)?;
        self.control.pointer(PointerInput::LeftButton(ButtonState::Pressed))?;
        let steps = u32::try_from((duration.as_millis() / DRAG_STEP.as_millis()).max(1)).unwrap_or(u32::MAX);
        // Сроки шагов считаются от начала: опоздавший шаг не удлиняет жест.
        let started = self.control.time().instant();
        for step in 1..=steps {
            // Доля пути: шаги равные, последний ровно в конечной точке.
            let share = step as f32 / steps as f32;
            self.wait_in_gesture(started + DRAG_STEP * step)?;
            self.move_to(SurfacePoint {
                x_px: from.x_px + (to.x_px - from.x_px) * share,
                y_px: from.y_px + (to.y_px - from.y_px) * share,
            })?;
        }
        self.control.pointer(PointerInput::LeftButton(ButtonState::Released))?;
        Ok(())
    }

    fn wheel(&self, at: SurfacePoint, lines: f32) -> Result<(), AgentError> {
        self.gesture_start()?;
        self.move_to(at)?;
        self.control.pointer(PointerInput::Wheel { lines })?;
        // Без окна кадров окна нет: конец щипка по простою колеса закрывает сам сеанс.
        self.wait_in_gesture(self.control.time().instant() + WHEEL_SETTLE)?;
        self.control.on_frame()?;
        Ok(())
    }

    fn volume_key(&self, key: DesktopKey, hold: Duration) -> Result<(), AgentError> {
        self.gesture_start()?;
        self.control.key(key, KeyEdge::Down, ButtonState::Released)?;
        self.wait_in_gesture(self.control.time().instant() + hold)?;
        self.control.key(key, KeyEdge::Up, ButtonState::Released)?;
        Ok(())
    }

    /// Жест начинается только на идущих часах приложения.
    fn gesture_start(&self) -> Result<(), AgentError> {
        Ok(ensure_running(self.control.time().as_ref())?)
    }

    /// Ждёт внутри жеста. Часы встали посреди него — палец и кнопки отменяются (не отпускаются: отпускание было бы
    /// тапом), и команда отвечает отказом.
    fn wait_in_gesture(&self, deadline: Instant) -> Result<(), AgentError> {
        if let Err(stands) = wait_until(self.control.time().as_ref(), deadline) {
            self.control.focus_lost()?;
            return Err(stands.into());
        }
        Ok(())
    }

    fn orientation(&self, orientation: DeviceOrientation) -> Result<(), AgentError> {
        let arrow = match orientation {
            DeviceOrientation::Portrait => DesktopKey::ArrowUp,
            DeviceOrientation::PortraitUpsideDown => DesktopKey::ArrowDown,
            DeviceOrientation::LandscapeLeft => DesktopKey::ArrowLeft,
            DeviceOrientation::LandscapeRight => DesktopKey::ArrowRight,
        };
        // Тот же жест, что у владельца: Ctrl + стрелка.
        self.control.key(arrow, KeyEdge::Down, ButtonState::Pressed)?;
        self.control.key(arrow, KeyEdge::Up, ButtonState::Pressed)?;
        Ok(())
    }

    fn answer_text(&self, answer: TextAnswer) -> Result<AgentReply, AgentError> {
        let prompt = self.prompts.take_open_prompt().ok_or(AgentError::NoOpenPrompt)?;
        self.control.answer_text(prompt.id, answer)?;
        Ok(AgentReply::Done)
    }
}
