//! Ручка владельца раздачи: то, что видят экран, маршрутизатор событий и журнал. Владелец один на процесс,
//! ручка клонируется.

use std::sync::Arc;

use camera_screen::{SceneSharingStatus, SceneSharingSwitch};

use super::control::{Control, SharingParts};
use super::telemetry::SharingTelemetry;

const LOG_TARGET: &str = "fasticamera::lan_sharing";

/// Закрывает владельца, когда уничтожена последняя ручка: порт закрыт, нить вышла.
struct CloseOnDrop(Arc<Control>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let settings = &self.0.deps().settings;
        let patience = settings.pause_close_wait + settings.server.stop_deadline;
        self.0.terminate(patience);
    }
}

/// Владелец раздачи сцен по сети.
///
/// Намерение человека живёт до закрытия приложения (в `settings.json` не пишется). Сервер работает, только когда
/// намерение «вкл» и приложение на экране; выключено — ни потока, ни порта.
#[derive(Clone)]
pub struct SceneSharingHandle {
    control: Arc<Control>,
    /// Приёмник журнала «чёрный ящик»: состояние раздачи пишет связь с экраном ([`super::SharingJournalFeed`]).
    journal: frame_journal::JournalSink,
    _close_on_last_drop: Arc<CloseOnDrop>,
}

impl SceneSharingHandle {
    /// Собирает владельца. `initial_intent` — закреп запуска (`lan_share.start`): `On` включает раздачу сразу.
    pub fn new(parts: SharingParts, initial_intent: SceneSharingSwitch) -> Self {
        let control = Control::new(parts, initial_intent);
        Self {
            _close_on_last_drop: Arc::new(CloseOnDrop(Arc::clone(&control))),
            control,
            journal: frame_journal::JournalSink::disabled(),
        }
    }

    /// Подключает журнал «чёрный ящик»: состояние раздачи будет писаться в него (без этого — не пишется).
    #[must_use]
    pub fn with_journal(mut self, sink: frame_journal::JournalSink) -> Self {
        self.journal = sink;
        self
    }

    /// Приёмник журнала для писателя состояния (пустышка, если журнал не подключён).
    pub fn journal_sink(&self) -> &frame_journal::JournalSink {
        &self.journal
    }

    /// Просьба экрана (нажатие на тумблер). Не блокирует: запуск и остановка идут на нити владельца.
    pub fn request(&self, switch: SceneSharingSwitch) {
        self.control.set_intent(switch);
    }

    /// Приложение ушло с экрана: порт закрывается ДО заморозки процесса. Единственное место, где вызывающий ждёт
    /// остановку, и ждёт ограниченно (`pause_close_wait_ms`): система замораживает процесс вскоре после паузы.
    pub fn app_paused(&self) {
        self.control.set_visible(false);
        let patience = self.control.deps().settings.pause_close_wait;
        if !self.control.wait_until_port_closed(patience) {
            tracing::warn!(
                target: LOG_TARGET,
                waited_ms = u64::try_from(patience.as_millis()).unwrap_or(u64::MAX),
                "порт раздачи не закрылся за время паузы: остановка продолжается в фоне"
            );
        }
    }

    /// Приложение вернулось на экран: если намерение «вкл», сервер открывается снова. Не блокирует.
    pub fn app_resumed(&self) {
        self.control.set_visible(true);
    }

    /// Ни нити владельца, ни порта.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.control.is_idle()
    }

    /// Намерение человека сейчас.
    pub fn intent(&self) -> SceneSharingSwitch {
        self.control.intent()
    }

    /// Номер последнего факта для экрана (дёшево, без замка): растёт на каждую смену факта.
    pub fn status_version(&self) -> u64 {
        self.control.status_version()
    }

    /// Номер и текст последнего факта, прочитанные вместе.
    pub fn status_snapshot(&self) -> (u64, SceneSharingStatus) {
        self.control.status_snapshot()
    }

    /// Срез для журнала.
    pub fn telemetry(&self) -> SharingTelemetry {
        self.control.telemetry()
    }
}
