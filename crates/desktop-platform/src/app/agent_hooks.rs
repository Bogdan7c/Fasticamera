//! То, чем сеанс агента пользуется сверх мыши, клавиш и снимка: пометки, воспроизведение, сценарии.

use std::sync::Arc;

use camera_source::{NoticeBoard, PlaybackTransport};

use super::scenarios::ScenarioRunner;

/// Ручки собранного приложения для агента ([`super::launch::DesktopApp::agent_hooks`]).
#[derive(Clone)]
pub struct AgentHooks {
    /// Доска пометок источника.
    pub notices: NoticeBoard,
    /// Управление воспроизведением; `None` — источника нет или он живой.
    pub transport: Option<Arc<dyn PlaybackTransport>>,
    /// Запуск сценариев приложения.
    pub scenarios: ScenarioRunner,
}
