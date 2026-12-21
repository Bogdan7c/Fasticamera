//! Протокол сокета агента: одна строка — одна команда, в ответ одна строка JSON.
//!
//! Команды агента разбирает `desktop_platform::agent::command::AgentCommand` (чистая функция). Транспорт
//! добавляет к ним вещи, которых у приложения нет:
//! * `snapshot ПУТЬ.png` — снимок в указанный файл (путь — остаток строки как есть, он отрезается ДО разбора
//!   команды: приложение о файлах ничего не знает); без пути снимок кладётся в папку прогона;
//! * `scene list` / `scene open ИМЯ|ПУТЬ` — сцены камеры симулятора: список и открытие (приложение
//!   перезапускается, ответ приходит, когда оно готово);
//! * `window-size Ш В` — окно экрана телефона просят принять размер не больше Ш×В физических пикселей; окно
//!   подгоняет его под пропорции телефона и отвечает тем, что вышло (только в режиме окна);
//! * `background` / `foreground` — приложение уходит в фон (экран убирается с поверхности окна, как при
//!   сворачивании на телефоне) и возвращается (на том же окне поднимается новая поверхность). Повтор не ошибка:
//!   ответ говорит `changed:false` (только в режиме окна; winit на Wayland о сворачивании не сообщает, и это
//!   единственный способ проверить уход и возврат поверхности на настоящем окне).
//!
//! Ответы:
//! ```text
//! {"ok":true}
//! {"ok":true,"snapshot":{"path":"…","width":1080,"height":2412}}
//! {"ok":true,"journal":{"total":0,"write_failures":0,"services":{"haptics":0,…}}}
//! {"ok":true,"window":{"width":441,"height":984}}      (ответ на window-size: размер окна после подгонки)
//! {"ok":true,"screen":"background","changed":true}    (ответ на background/foreground: где экран теперь)
//! {"ok":true,"report":…}                             (сцены, пометки, воспроизведение, сценарий)
//! {"ok":false,"error":"…"}
//! ```

use std::path::PathBuf;

use desktop_platform::agent::command::{AgentCommand, CommandParseError};
use desktop_platform::run_journal::{JournalSnapshot, StubService};
use serde_json::{Value, json};

/// Слово команды снимка.
const SNAPSHOT_WORD: &str = "snapshot";
/// Слово команд сцен.
const SCENE_WORD: &str = "scene";
/// Слово команды размера окна.
const WINDOW_SIZE_WORD: &str = "window-size";
/// Наибольшая сторона окна, которую принимает команда: защита от опечатки «window-size 99999999 1».
const MAX_WINDOW_SIDE_PX: u32 = 16_384;

/// Размер окна в физических пикселях, как его задаёт команда.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowSizeRequest {
    /// Ширина.
    pub width_px: u32,
    /// Высота.
    pub height_px: u32,
}

/// Слово команды ухода в фон.
const BACKGROUND_WORD: &str = "background";
/// Слово команды возврата из фона.
const FOREGROUND_WORD: &str = "foreground";

/// Где должен быть экран телефона: на поверхности окна или убран.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenSide {
    /// Приложение в фоне: поверхности нет.
    Background,
    /// Приложение на переднем плане: экран показан на поверхности окна.
    Foreground,
}

impl ScreenSide {
    /// Слово в ответе JSON.
    pub fn word(self) -> &'static str {
        match self {
            Self::Background => BACKGROUND_WORD,
            Self::Foreground => FOREGROUND_WORD,
        }
    }
}

/// Что случилось с экраном по команде.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenTransition {
    /// Экран перешёл на другую сторону.
    Changed,
    /// Экран уже был на нужной стороне: ничего не делалось.
    AlreadyThere,
}

/// Итог команды `background` / `foreground`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenOutcome {
    /// Где экран теперь.
    pub side: ScreenSide,
    /// Менялось ли что-то.
    pub transition: ScreenTransition,
}

/// Разобранная строка транспорта.
#[derive(Debug, Clone, PartialEq)]
pub enum TransportCommand {
    /// Команда приложения; `snapshot_path` задан только у `snapshot ПУТЬ`.
    Agent {
        /// Команда агента.
        command: AgentCommand,
        /// Куда записать снимок (`None` — в папку прогона).
        snapshot_path: Option<PathBuf>,
    },
    /// Размер окна.
    WindowSize(WindowSizeRequest),
    /// Уход экрана в фон или возврат.
    Screen(ScreenSide),
    /// Список сцен.
    SceneList,
    /// Открыть сцену по имени или пути.
    SceneOpen(String),
}

/// Строка не разобрана.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportParseError {
    /// Ошибка разбора команды приложения.
    #[error(transparent)]
    Command(#[from] CommandParseError),
    /// Команда `scene` задана неверно.
    #[error("scene ждёт: scene list | scene open ИМЯ|ПУТЬ")]
    Scene,
    /// Размер окна задан неверно.
    #[error("window-size ждёт два целых числа от 1 до {MAX_WINDOW_SIDE_PX}: window-size ШИРИНА ВЫСОТА")]
    WindowSize,
}

/// Путь снимка из строки `snapshot ПУТЬ`: остаток после слова, без пробелов по краям. `None` — это не
/// `snapshot` или пути нет. Клиент `ctl` пользуется тем же правилом, чтобы сделать путь абсолютным.
pub fn snapshot_path_in(line: &str) -> Option<&str> {
    let (word, rest) = line.trim().split_once(char::is_whitespace)?;
    let path = rest.trim();
    (word == SNAPSHOT_WORD && !path.is_empty()).then_some(path)
}

/// Разбирает строку сокета.
pub fn parse_transport_line(line: &str) -> Result<TransportCommand, TransportParseError> {
    let trimmed = line.trim();
    if let Some(path) = snapshot_path_in(trimmed) {
        return Ok(TransportCommand::Agent {
            command: AgentCommand::Snapshot,
            snapshot_path: Some(PathBuf::from(path)),
        });
    }
    if trimmed.split_whitespace().next() == Some(WINDOW_SIZE_WORD) {
        return parse_window_size(trimmed).map(TransportCommand::WindowSize);
    }
    if trimmed.split_whitespace().next() == Some(SCENE_WORD) {
        return parse_scene(trimmed);
    }
    // Слова фона — без аргументов: «background 5» не молчаливо принимается, а уходит в разбор агента и отвергается.
    match trimmed {
        BACKGROUND_WORD => return Ok(TransportCommand::Screen(ScreenSide::Background)),
        FOREGROUND_WORD => return Ok(TransportCommand::Screen(ScreenSide::Foreground)),
        _ => {}
    }
    Ok(TransportCommand::Agent {
        command: AgentCommand::parse(trimmed)?,
        snapshot_path: None,
    })
}

/// `scene list` или `scene open ОСТАТОК` (остаток строки — имя или путь как есть, с пробелами).
fn parse_scene(line: &str) -> Result<TransportCommand, TransportParseError> {
    let rest = line.strip_prefix(SCENE_WORD).map(str::trim).unwrap_or_default();
    let (action, argument) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    match (action, argument.trim()) {
        ("list", "") => Ok(TransportCommand::SceneList),
        ("open", name) if !name.is_empty() => Ok(TransportCommand::SceneOpen(name.to_owned())),
        _ => Err(TransportParseError::Scene),
    }
}

fn parse_window_size(line: &str) -> Result<WindowSizeRequest, TransportParseError> {
    let arguments: Vec<&str> = line.split_whitespace().skip(1).collect();
    let [width, height] = arguments.as_slice() else {
        return Err(TransportParseError::WindowSize);
    };
    let side = |text: &str| {
        text.parse::<u32>()
            .ok()
            .filter(|value| (1..=MAX_WINDOW_SIDE_PX).contains(value))
            .ok_or(TransportParseError::WindowSize)
    };
    Ok(WindowSizeRequest {
        width_px: side(width)?,
        height_px: side(height)?,
    })
}

/// Ответ сокета.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    /// Выполнено.
    Done,
    /// Снимок записан в файл.
    Snapshot {
        /// Где лежит PNG.
        path: PathBuf,
        /// Ширина, пикселей.
        width: u32,
        /// Высота, пикселей.
        height: u32,
    },
    /// Счётчики журнала заглушек.
    Journal(JournalSummary),
    /// Окно приняло размер (физические пиксели): после подгонки под пропорции телефона.
    Window(WindowSizeRequest),
    /// Экран ушёл в фон или вернулся (или уже был там).
    Screen(ScreenOutcome),
    /// Отчёт: сцены, пометки, воспроизведение, сценарий.
    Report(Value),
    /// Не выполнено, с причиной.
    Failure(String),
}

/// Счётчики журнала в виде, готовом для ответа.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalSummary {
    /// Всего обращений.
    pub total: u64,
    /// Строки, которые не удалось записать в файл.
    pub write_failures: u64,
    /// Обращения по службам (все службы, в порядке `StubService::ALL`; нули тоже).
    pub services: Vec<(&'static str, u64)>,
}

impl From<&JournalSnapshot> for JournalSummary {
    fn from(snapshot: &JournalSnapshot) -> Self {
        Self {
            total: snapshot.total(),
            write_failures: snapshot.write_failures(),
            services: StubService::ALL
                .iter()
                .map(|service| (service.name(), snapshot.count(*service)))
                .collect(),
        }
    }
}

impl Reply {
    /// Ответ-отказ с причиной.
    pub fn failure(reason: impl Into<String>) -> Self {
        Self::Failure(reason.into())
    }

    /// Выполнена ли команда.
    pub fn is_ok(&self) -> bool {
        !matches!(self, Self::Failure(_))
    }

    /// Строка JSON без перевода строки на конце.
    pub fn to_json_line(&self) -> String {
        let value: Value = match self {
            Self::Done => json!({ "ok": true }),
            Self::Snapshot { path, width, height } => json!({
                "ok": true,
                "snapshot": { "path": path.display().to_string(), "width": width, "height": height },
            }),
            Self::Journal(summary) => {
                let services: serde_json::Map<String, Value> = summary
                    .services
                    .iter()
                    .map(|(name, count)| ((*name).to_owned(), json!(count)))
                    .collect();
                json!({
                    "ok": true,
                    "journal": {
                        "total": summary.total,
                        "write_failures": summary.write_failures,
                        "services": services,
                    },
                })
            }
            Self::Window(applied) => json!({
                "ok": true,
                "window": { "width": applied.width_px, "height": applied.height_px },
            }),
            Self::Screen(outcome) => json!({
                "ok": true,
                "screen": outcome.side.word(),
                "changed": outcome.transition == ScreenTransition::Changed,
            }),
            Self::Report(report) => json!({ "ok": true, "report": report }),
            Self::Failure(reason) => json!({ "ok": false, "error": reason }),
        };
        value.to_string()
    }
}

#[cfg(test)]
#[path = "protocol_tests.rs"]
mod tests;
