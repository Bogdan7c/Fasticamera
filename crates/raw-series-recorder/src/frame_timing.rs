//! Время на кадр внутри серии: где конвейер записи тратит бюджет кадра.
//!
//! Зачем: при 60 к/с у каждой стадии 16,7 мс на кадр, и когда очередь начинает переполняться,
//! нужно знать причину — подготовка кадра (порт + копия + CRC), ожидание свободной ячейки, запись
//! ячейки во флеш или хвост после кадра (гироскоп). Учёт дешёвый (метки `Instant` на кадр) и
//! пишется в лог при закрытии серии.

use std::time::Duration;

/// Фазы обработки одного кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FramePhase {
    /// Стадия A: вызов порта (fence, блокировка буфера) + копия в ячейку + CRC32C.
    StageFrame,
    /// Стадия A: ожидание свободной ячейки (только когда флеш не успевает; обычно фаза пуста).
    WaitForCell,
    /// Стадия B: запись ячейки во флеш + строка журнала.
    WriteCell,
    /// Стадия A: хвост после кадра — гироскоп и учёт окончания серии.
    AfterFrame,
}

/// Накопитель длительностей по фазам за одну серию.
#[derive(Debug, Default)]
pub(crate) struct FrameTimings {
    stage_frame: Vec<Duration>,
    wait_for_cell: Vec<Duration>,
    write_cell: Vec<Duration>,
    after_frame: Vec<Duration>,
}

impl FrameTimings {
    fn samples_mut(&mut self, phase: FramePhase) -> &mut Vec<Duration> {
        match phase {
            FramePhase::StageFrame => &mut self.stage_frame,
            FramePhase::WaitForCell => &mut self.wait_for_cell,
            FramePhase::WriteCell => &mut self.write_cell,
            FramePhase::AfterFrame => &mut self.after_frame,
        }
    }

    pub(crate) fn record(&mut self, phase: FramePhase, spent: Duration) {
        self.samples_mut(phase).push(spent);
    }

    /// Добавляет замеры другой стадии (стадия B присылает свои при закрытии серии).
    pub(crate) fn extend(&mut self, phase: FramePhase, spent: Vec<Duration>) {
        self.samples_mut(phase).extend(spent);
    }

    /// Сводка фазы: p50 / p95 / max в миллисекундах; `None` — фаза ни разу не измерена.
    pub(crate) fn summary(&self, phase: FramePhase) -> Option<PhaseSummary> {
        let samples = match phase {
            FramePhase::StageFrame => &self.stage_frame,
            FramePhase::WaitForCell => &self.wait_for_cell,
            FramePhase::WriteCell => &self.write_cell,
            FramePhase::AfterFrame => &self.after_frame,
        };
        PhaseSummary::of(samples)
    }

    /// Пишет сводку в лог одной строкой (для замеров на телефоне: logcat пишется в файл).
    pub(crate) fn log_summary(&self, series_id: &str) {
        let describe = |phase| {
            self.summary(phase)
                .map_or_else(|| "нет".to_owned(), |summary| summary.to_string())
        };
        tracing::info!(
            series_id,
            stage_frame = %describe(FramePhase::StageFrame),
            wait_for_cell = %describe(FramePhase::WaitForCell),
            write_cell = %describe(FramePhase::WriteCell),
            after_frame = %describe(FramePhase::AfterFrame),
            "рекордер серий: время на кадр (p50 / p95 / max, мс)"
        );
    }
}

/// Перцентили одной фазы.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PhaseSummary {
    pub(crate) count: usize,
    pub(crate) p50: Duration,
    pub(crate) p95: Duration,
    pub(crate) max: Duration,
}

impl PhaseSummary {
    /// Перцентиль по ближайшему рангу — значение из выборки, без интерполяции.
    fn of(samples: &[Duration]) -> Option<Self> {
        if samples.is_empty() {
            return None;
        }
        let mut sorted = samples.to_vec();
        sorted.sort_unstable();
        let at = |fraction: f64| {
            // Ранг ближайшего сверху: ceil(fraction · n), от 1 до n.
            let rank = ((fraction * sorted.len() as f64).ceil() as usize).clamp(1, sorted.len());
            sorted[rank - 1]
        };
        Some(Self {
            count: sorted.len(),
            p50: at(0.50),
            p95: at(0.95),
            max: sorted[sorted.len() - 1],
        })
    }
}

impl std::fmt::Display for PhaseSummary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let millis = |value: Duration| value.as_secs_f64() * 1e3;
        write!(
            formatter,
            "{:.2} / {:.2} / {:.2} (n={})",
            millis(self.p50),
            millis(self.p95),
            millis(self.max),
            self.count
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_uses_nearest_rank_per_phase_and_keeps_phases_apart() {
        let mut timings = FrameTimings::default();
        // 20 замеров порта: 1..=19 мс и одна остановка 100 мс; запись — один замер.
        for millis in 1..=19 {
            timings.record(FramePhase::StageFrame, Duration::from_millis(millis));
        }
        timings.record(FramePhase::StageFrame, Duration::from_millis(100));
        timings.record(FramePhase::WriteCell, Duration::from_millis(7));

        let port = timings.summary(FramePhase::StageFrame).expect("порт измерен");
        assert_eq!(port.count, 20);
        assert_eq!(port.p50, Duration::from_millis(10));
        assert_eq!(port.p95, Duration::from_millis(19));
        assert_eq!(port.max, Duration::from_millis(100));
        assert_eq!(
            timings.summary(FramePhase::WriteCell).map(|s| s.p50),
            Some(Duration::from_millis(7))
        );
        assert_eq!(timings.summary(FramePhase::AfterFrame), None);
        assert_eq!(port.to_string(), "10.00 / 19.00 / 100.00 (n=20)");
    }
}
