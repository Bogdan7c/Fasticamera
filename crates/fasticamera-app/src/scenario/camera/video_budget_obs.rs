//! Срез рендера для замера бюджета (`video-budget`): то, что шагу сценария нужно знать о потоке рендера, кроме
//! диагностики видеопути ([`ProbeObs`](super::video_ui_smoke_obs::ProbeObs)).
//!
//! Шаг не ходит за состоянием рендера сам (как и остальные шаги `video_ui_smoke`): тик сценария снимает
//! [`MeasureObs`] один раз и кладёт в [`TickObs::measure`](super::video_ui_smoke_obs::TickObs). Поэтому каждое
//! решение шага («окно началось», «маска действует», «потери выросли») проверяется юнит-тестом на искусственном
//! наблюдении, без рендера и телефона.

use std::time::Duration;

use render_loop::config::{DEFAULT_DIAGNOSTICS_POLL_INTERVAL_MS, LateLatchMode};
use render_loop::path_timing::VideoPathTiming;
use render_loop::viewfinder::GpuWorkSuppression;

use super::video_budget_denoiser::DenoiserReading;
use super::video_budget_stabilizer::StabilizerReading;
use super::video_render_integrity::RenderRecordingIntegrity;
use crate::gpu_services::RenderObservation;

/// Состояние потока рендера на одном тике.
#[derive(Debug, Clone, PartialEq)]
pub struct MeasureObs {
    /// Постоянный измеритель видеопути: сводки текущего окна замера (`window.number` растёт командой начала окна).
    pub timing: VideoPathTiming,
    /// Накопительные счётчики потерь записи за жизнь процесса: от них шаг считает разность за свою запись.
    pub integrity: RenderRecordingIntegrity,
    /// Показание стабилизатора: активен ли он и его накопительные счётчики (от них шаг считает разность за запись).
    pub stabilizer: StabilizerReading,
    /// Показание шумодава видоискателя: работает ли он и его накопительные счётчики вместе со счётчиками плана зума и
    /// параметров кадра (от них шаг считает разность за запись, как у стабилизатора).
    pub denoiser: DenoiserReading,
    /// Какие работы GPU подавлены СЕЙЧАС (по статусу рендера, а не по доставке команды).
    pub gpu_work_suppression: GpuWorkSuppression,
    /// Применённый поздний захват камеры перед опросом (по статусу выбора линии кадра).
    pub late_latch: LateLatchMode,
}

impl MeasureObs {
    /// Срез из наблюдения рендера; `None` — рендер недоступен или видоискателя (бэкенда камеры) нет.
    pub fn from_render(observation: &RenderObservation) -> Option<Self> {
        let RenderObservation::Live { status, .. } = observation else {
            return None;
        };
        let viewfinder = status.backend.viewfinder.as_ref()?;
        Some(Self {
            timing: status.video_path_timing,
            integrity: RenderRecordingIntegrity::of(&viewfinder.video_probe),
            stabilizer: StabilizerReading::of(&viewfinder.video_probe),
            denoiser: DenoiserReading::of(
                &viewfinder.denoise,
                &viewfinder.counters,
                &viewfinder.video_probe,
                Duration::from_millis(DEFAULT_DIAGNOSTICS_POLL_INTERVAL_MS),
            ),
            gpu_work_suppression: viewfinder.gpu_work_suppression,
            late_latch: status.present_target.selection.late_latch,
        })
    }
}
