//! Исполнение команд агента: мышь, клавиши и снимок через то же управление настольной сборкой, что у окна.
//!
//! Агент ведёт мышь, а не «касания в обход»: так команда проверяет тот же путь, по которому нажимает владелец
//! (мышь → касание телефона → маршрутизатор → экран). Время нажатий — настоящее: удержание ждёт на потоке агента,
//! а кадры экрана тем временем идут своим тактом (долгое нажатие распознаётся по кадрам, как на телефоне).

use std::sync::Arc;
use std::time::Duration;

use gpu_vulkan::swapchain::ScreenImage;
use shell_contract::orientation::DeviceOrientation;
use shell_contract::touch::SurfacePoint;

use super::command::AgentCommand;
use crate::app::control::{ControlError, DesktopControl};
use crate::app::prompts::PromptBoard;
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

/// Ответ на команду.
#[derive(Debug, Clone)]
pub enum AgentReply {
    /// Выполнено.
    Done,
    /// Снимок экрана (транспорт сохраняет его файлом).
    Snapshot(Arc<ScreenImage>),
    /// Счётчики журнала заглушек.
    Journal(JournalSnapshot),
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
}

/// Сеанс агента над запущенной настольной сборкой.
pub struct AgentSession {
    control: Arc<DesktopControl>,
    prompts: PromptBoard,
    journal: RunJournal,
}

impl AgentSession {
    /// Сеанс над управлением, доской запросов ввода и журналом прогона приложения.
    pub fn new(control: Arc<DesktopControl>, prompts: PromptBoard, journal: RunJournal) -> Self {
        Self {
            control,
            prompts,
            journal,
        }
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
                std::thread::sleep(*duration);
                Ok(AgentReply::Done)
            }
            AgentCommand::Quit => Ok(AgentReply::Quit),
        }
    }

    fn move_to(&self, at: SurfacePoint) -> Result<(), AgentError> {
        let mapping = CursorMapping {
            point: at,
            placement: CursorPlacement::Inside,
        };
        Ok(self.control.pointer(PointerInput::Moved(mapping))?)
    }

    fn hold_at(&self, at: SurfacePoint, hold: Duration) -> Result<(), AgentError> {
        self.move_to(at)?;
        self.control.pointer(PointerInput::LeftButton(ButtonState::Pressed))?;
        std::thread::sleep(hold);
        self.control.pointer(PointerInput::LeftButton(ButtonState::Released))?;
        Ok(())
    }

    fn drag(&self, from: SurfacePoint, to: SurfacePoint, duration: Duration) -> Result<(), AgentError> {
        self.move_to(from)?;
        self.control.pointer(PointerInput::LeftButton(ButtonState::Pressed))?;
        let steps = (duration.as_millis() / DRAG_STEP.as_millis()).max(1);
        for step in 1..=steps {
            // Доля пути: шаги равные, последний ровно в конечной точке.
            let share = step as f32 / steps as f32;
            std::thread::sleep(DRAG_STEP);
            self.move_to(SurfacePoint {
                x_px: from.x_px + (to.x_px - from.x_px) * share,
                y_px: from.y_px + (to.y_px - from.y_px) * share,
            })?;
        }
        self.control.pointer(PointerInput::LeftButton(ButtonState::Released))?;
        Ok(())
    }

    fn wheel(&self, at: SurfacePoint, lines: f32) -> Result<(), AgentError> {
        self.move_to(at)?;
        self.control.pointer(PointerInput::Wheel { lines })?;
        // Без окна кадров окна нет: конец щипка по простою колеса закрывает сам сеанс.
        std::thread::sleep(WHEEL_SETTLE);
        self.control.on_frame()?;
        Ok(())
    }

    fn volume_key(&self, key: DesktopKey, hold: Duration) -> Result<(), AgentError> {
        self.control.key(key, KeyEdge::Down, ButtonState::Released)?;
        std::thread::sleep(hold);
        self.control.key(key, KeyEdge::Up, ButtonState::Released)?;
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
