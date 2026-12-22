//! Опрос диагностики бэкенда и перенос его ответа в статус потока: период экрана для пейсинга, счётчики GPU и
//! неудачные detach. Сам бэкенд вызывается только через `guarded` — паника в опросе переводит поток в `Faulted`.

use std::time::Instant;

use super::{LOG_TARGET, RenderWorker};
use crate::backend::{BackendDiagnostics, DisplayBackend, DisplayInfo};
use crate::step_mode::periodic_work_due;
use crate::thread::frame_clock::FrameClock;
use crate::thread::status::BackendHealth;

impl<B: DisplayBackend, C: FrameClock> RenderWorker<B, C> {
    pub(super) fn poll_diagnostics_if_due(&mut self) {
        if periodic_work_due(self.next_diagnostics_at) {
            self.poll_diagnostics();
        }
    }

    pub(super) fn poll_diagnostics(&mut self) {
        self.next_diagnostics_at = Instant::now() + self.config.diagnostics_poll_interval();
        let Some(diagnostics) = self.guarded(DisplayBackend::diagnostics) else {
            return;
        };
        // Период экрана спрашиваем у бэкенда на каждом опросе: режим дисплея меняется на ходу
        // (OxygenOS поднимает 60 -> 120 Гц после первого касания).
        self.adopt_reported_refresh_cycle(diagnostics.display.as_ref());
        self.status.pacing = self.pacing.snapshot();
        self.status.present_target = self.present_target.snapshot();
        self.status.adpf = self.adpf.snapshot();
        self.status.display = diagnostics.display.clone();
        self.adopt_backend_health(&diagnostics);
    }

    /// Переносит счётчики бэкенда (объекты GPU, validation, неудачные detach) в статус.
    pub(super) fn adopt_backend_health(&mut self, diagnostics: &BackendDiagnostics) {
        self.status.backend = BackendHealth::from_diagnostics(diagnostics);
        self.adopt_backend_path_timing(diagnostics.video_path_timing);
    }

    /// Громко сообщает о новых неудачных detach: окно уже возвращено и квитанция подтверждается
    /// (оболочка не должна зависнуть), но Vulkan-объекты утекли, и это не должно быть тихим.
    pub(super) fn report_new_detach_failures(&self, failures_before: u64) {
        let failures_now = self.status.backend.detach_failures;
        if failures_now > failures_before {
            tracing::error!(
                target: LOG_TARGET,
                detach_failures = failures_now,
                "detach не освободил GPU-объекты: ANativeWindow возвращён и квитанция подтверждена, но VkSurfaceKHR/swapchain утекли и могут удерживать подключение производителя к окну"
            );
        }
    }

    /// Пейсинг судит по РЕАЛЬНОМУ периоду экрана, если бэкенд его знает: система может
    /// держать 90 Гц, хотя просили 120, и тогда сравнение с 120 Гц дало бы ложные пропуски.
    /// Пока период неизвестен (или цепочки нет, как после `detach`), остаётся последнее
    /// известное значение: изначально это запасной период из `preferred_frame_rate_hz`.
    pub(super) fn adopt_reported_refresh_cycle(&mut self, display: Option<&DisplayInfo>) {
        let Some(period) = display.and_then(|info| info.refresh_cycle) else {
            return;
        };
        // Дрожание измерения (единицы мкс) период не меняет: смена логируется только настоящая.
        if self.pacing.set_refresh_period(period) {
            tracing::info!(target: LOG_TARGET, period_us = period.as_micros(), "пейсинг переключён на реальный период экрана");
        }
        // Отчёт — по периоду, который реально судит пейсинг (а не по последнему шумному замеру).
        self.status.pacing_refresh_period = self.pacing.refresh_period();
    }
}
