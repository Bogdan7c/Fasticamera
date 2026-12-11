//! Измеритель видеопути на уровне потока рендера (сессия video 11a): команда окна и сборка раздела статуса.
//!
//! Сами замеры круга потока делает `run_iteration` через `LoopTiming`; здесь — то, что связывает их с бэкендом и
//! статусом: команда начала окна (сброс своих и бэкендовых сводок, мгновенное обновление статуса, чтобы сценарий не
//! видел старый номер окна до очередного опроса) и слияние части бэкенда из диагностики.

use super::RenderWorker;
use crate::backend::DisplayBackend;
use crate::path_timing::{BackendPathTiming, TimingCommand, VideoPathTiming};
use crate::thread::frame_clock::FrameClock;

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    /// Применяет команду измерителю между кадрами.
    pub(super) fn apply_timing_command(&mut self, command: TimingCommand) {
        match command {
            TimingCommand::StartWindow => {
                self.loop_timing.start_window();
                // Неисправный бэкенд не вызывается (`guarded`): его сводки уже не меняются.
                self.guarded(|backend| backend.start_measurement_window());
                // Сразу нулевой раздел с новым номером окна: до опроса диагностики (до 250 мс) статус не должен
                // показывать данные прошлого окна.
                self.adopt_backend_path_timing(self.backend_path_timing.reset_for_new_window());
                tracing::info!(
                    target: super::LOG_TARGET,
                    window = self.loop_timing.window().number,
                    "начато новое окно замера видеопути"
                );
            }
        }
    }

    /// Принимает часть измерителя от бэкенда и пересобирает раздел статуса вместе с кругом потока.
    pub(super) fn adopt_backend_path_timing(&mut self, backend: BackendPathTiming) {
        self.backend_path_timing = backend;
        self.status.video_path_timing = VideoPathTiming::from_parts(
            self.loop_timing.window(),
            self.loop_timing.snapshot(),
            self.backend_path_timing,
        );
        // Подсказка системе по шагам видео — состояние потока (не бэкенда): кладётся в тот же раздел отчёта замера.
        self.status.video_path_timing.performance_hint = self.adpf.video_step_status();
    }
}
