//! Команды видеопути на потоке рендера: приём команды и учёт итогов, пришедших позже самой команды.
//!
//! Большинство команд видеопути выполняются сразу: бэкенд отвечает итогом, поток пишет его в журнал статуса.
//! Подключение кодера (`AttachEncoder`) исключение: цель кодера строится на служебном потоке (сотни миллисекунд на
//! swapchain 4K), и поток рендера всё это время показывает видоискатель. Бэкенд отвечает на команду
//! [`VideoProbeCommandOutcome::AttachInFlight`] (в журнал не пишется), а настоящий итог забирает
//! [`RenderWorker::collect_finished_video_probe_commands`] на следующих пробуждениях.

use super::super::frame_clock::FrameClock;
use super::RenderWorker;
use crate::backend::DisplayBackend;
use crate::viewfinder::{VideoProbeCommand, VideoProbeCommandOutcome};

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    /// Применяет команду видеопути и учитывает её итог. «Принято, идёт» ([`VideoProbeCommandOutcome::AttachInFlight`])
    /// журнал не засчитывает: ждущий подтверждения увидит только настоящий итог.
    pub(super) fn handle_video_probe_command(&mut self, command: VideoProbeCommand) {
        let kind = command.kind();
        let outcome = self
            .guarded(|backend| backend.apply_video_probe_command(command))
            .unwrap_or(VideoProbeCommandOutcome::Unsupported);
        // Отмена подключения (стоп, снятие взвода) завершает его в том же обработчике. Её запись идёт РАНЬШЕ итога самой
        // команды: ждущий итог стопа или снятия взвода читает `last`, и он должен остаться записью его команды.
        let cancelled_pending_attach = self.note_finished_video_probe_commands();
        self.status.video_probe_commands.note(kind, outcome);
        // Обновляем диагностику бэкенда сразу при ответе на Attach/Detach, чтобы сценарий увидел последние метки и
        // счётчик `frames_composed` до закрытия кодера (`finish()`).
        if let Some(diagnostics) = self.guarded(|backend| backend.diagnostics()) {
            self.adopt_backend_health(&diagnostics);
        }
        if cancelled_pending_attach {
            // Приложение ждёт итог подключения: редкая публикация «по сроку» задержала бы его.
            self.publish_now();
        }
    }

    /// Забирает итоги команд, завершившихся после своего ответа (подключение кодера вне потока рендера), и пишет их
    /// в журнал. Публикует статус сразу: приложение ждёт итог подключения, а редкая публикация «по сроку» задержала
    /// бы начало записи до четверти секунды.
    pub(super) fn collect_finished_video_probe_commands(&mut self) {
        if !self.note_finished_video_probe_commands() {
            return;
        }
        if let Some(diagnostics) = self.guarded(|backend| backend.diagnostics()) {
            self.adopt_backend_health(&diagnostics);
        }
        self.publish_now();
    }

    /// Переносит итоги отложенных команд бэкенда в журнал статуса (без публикации). `true` — итоги были.
    fn note_finished_video_probe_commands(&mut self) -> bool {
        let finished = self
            .guarded(|backend| backend.drain_finished_video_probe_commands())
            .unwrap_or_default();
        let any = !finished.is_empty();
        for record in finished {
            self.status.video_probe_commands.note(record.kind, record.outcome);
        }
        any
    }
}
