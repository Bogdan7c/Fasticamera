//! Время на кадр внутри сцены: где конвейер записи тратит бюджет кадра.
//!
//! Зачем: при 60 к/с у каждой стадии 16,7 мс на кадр, и когда очередь начинает переполняться,
//! нужно знать причину — подготовка кадра (порт + копия + CRC), капля ответа камеры, ожидание свободной
//! ячейки, запись байтов на накопитель или прочая работа писателя (капли, строки индекса и датчиков, звук).
//! Учёт дешёвый (метки `Instant` на кадр), копится в потоке без замков и отдаётся при выходе потока
//! ([`StageTimings::into_costs`], [`WriterTimings::into_costs`]); сводка пишется и в лог.

use std::time::Duration;

use crate::run_report::{PhaseSummary, StageCosts, WriterCosts};

/// Фазы стадии A (один поток кадров). Не пересекаются.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StagePhase {
    /// Вызов порта (fence, блокировка буфера) + копия в ячейку + CRC32C.
    StageFrame,
    /// Капля полного ответа камеры (`write_blob`).
    WriteBlob,
    /// Ожидание свободной ячейки (только когда накопитель не успевает; обычно фаза пуста).
    WaitForCell,
    /// Первый кадр нового потока: описание новой камеры, новый сегмент у писателя, новые ячейки. Всё это время кадры
    /// копятся в очереди, поэтому фаза обязана быть короче её глубины.
    SwitchStream,
}

/// Фазы стадии B (поток записи).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WriterPhase {
    /// Вызов записи кадра целиком.
    FrameCall,
    /// Часть вызова, потраченная на `write` в файл кадров (меряет приёмник).
    FrameBytesToStorage,
    /// Остаток вызова: капля ответа, строка индекса, новый сегмент.
    FrameOtherWork,
    /// Круг датчиков.
    SensorRound,
    /// Один элемент звука.
    AudioItem,
    /// Смена потока, пауза, продолжение, строка описи памяти.
    ControlCommand,
}

/// Замеры одной фазы.
#[derive(Debug, Default)]
struct PhaseSamples(Vec<Duration>);

impl PhaseSamples {
    fn record(&mut self, spent: Duration) {
        self.0.push(spent);
    }

    /// Сводка; `None` — фаза ни разу не измерена.
    fn summary(&self) -> Option<PhaseSummary> {
        summarize(&self.0)
    }
}

/// Накопитель стадии A за жизнь одного потока кадров.
#[derive(Debug, Default)]
pub(crate) struct StageTimings {
    stage_frame: PhaseSamples,
    write_blob: PhaseSamples,
    wait_for_cell: PhaseSamples,
    switch_stream: PhaseSamples,
}

impl StageTimings {
    pub(crate) fn record(&mut self, phase: StagePhase, spent: Duration) {
        match phase {
            StagePhase::StageFrame => &mut self.stage_frame,
            StagePhase::WriteBlob => &mut self.write_blob,
            StagePhase::WaitForCell => &mut self.wait_for_cell,
            StagePhase::SwitchStream => &mut self.switch_stream,
        }
        .record(spent);
    }

    pub(crate) fn into_costs(self) -> StageCosts {
        StageCosts {
            stage_frame: self.stage_frame.summary(),
            write_blob: self.write_blob.summary(),
            wait_for_cell: self.wait_for_cell.summary(),
            switch_stream: self.switch_stream.summary(),
        }
    }
}

/// Накопитель стадии B за жизнь потока записи.
#[derive(Debug, Default)]
pub(crate) struct WriterTimings {
    frame_call: PhaseSamples,
    frame_bytes_to_storage: PhaseSamples,
    frame_other_work: PhaseSamples,
    sensor_round: PhaseSamples,
    audio_item: PhaseSamples,
    control_command: PhaseSamples,
}

impl WriterTimings {
    pub(crate) fn record(&mut self, phase: WriterPhase, spent: Duration) {
        match phase {
            WriterPhase::FrameCall => &mut self.frame_call,
            WriterPhase::FrameBytesToStorage => &mut self.frame_bytes_to_storage,
            WriterPhase::FrameOtherWork => &mut self.frame_other_work,
            WriterPhase::SensorRound => &mut self.sensor_round,
            WriterPhase::AudioItem => &mut self.audio_item,
            WriterPhase::ControlCommand => &mut self.control_command,
        }
        .record(spent);
    }

    /// Записывает вызов записи кадра: целиком, из него на накопитель и остаток. Остаток — разность, поэтому
    /// фазы не пересекаются и сумма «на накопитель + остаток» равна вызову.
    pub(crate) fn record_frame_call(&mut self, call: Duration, bytes_to_storage: Duration) {
        let bytes_to_storage = bytes_to_storage.min(call);
        self.record(WriterPhase::FrameCall, call);
        self.record(WriterPhase::FrameBytesToStorage, bytes_to_storage);
        self.record(WriterPhase::FrameOtherWork, call - bytes_to_storage);
    }

    pub(crate) fn into_costs(self) -> WriterCosts {
        WriterCosts {
            frame_call: self.frame_call.summary(),
            frame_bytes_to_storage: self.frame_bytes_to_storage.summary(),
            frame_other_work: self.frame_other_work.summary(),
            sensor_round: self.sensor_round.summary(),
            audio_item: self.audio_item.summary(),
            control_command: self.control_command.summary(),
        }
    }
}

/// Строка сводки для лога.
pub(crate) fn describe(summary: Option<PhaseSummary>) -> String {
    summary.map_or_else(|| "нет".to_owned(), |summary| summary.to_string())
}

/// Перцентиль по ближайшему рангу — значение из выборки, без интерполяции.
fn summarize(samples: &[Duration]) -> Option<PhaseSummary> {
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
    Some(PhaseSummary {
        count: sorted.len(),
        p50: at(0.50),
        p95: at(0.95),
        max: sorted[sorted.len() - 1],
        total: sorted.iter().sum(),
    })
}

impl std::fmt::Display for PhaseSummary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let millis = |value: Duration| value.as_secs_f64() * 1e3;
        write!(
            formatter,
            "{:.2} / {:.2} / {:.2}, сумма {:.1} (n={})",
            millis(self.p50),
            millis(self.p95),
            millis(self.max),
            millis(self.total),
            self.count
        )
    }
}

/// Пишет сводку стадии A в лог одной строкой (для замеров на телефоне: logcat пишется в файл).
pub(crate) fn log_stage_costs(thread: &str, costs: &StageCosts) {
    tracing::info!(
        thread,
        stage_frame = %describe(costs.stage_frame),
        write_blob = %describe(costs.write_blob),
        wait_for_cell = %describe(costs.wait_for_cell),
        switch_stream = %describe(costs.switch_stream),
        "рекордер сцены: время на кадр (p50 / p95 / max, сумма, мс)"
    );
}

/// То же для стадии B.
pub(crate) fn log_writer_costs(costs: &WriterCosts) {
    tracing::info!(
        frame_call = %describe(costs.frame_call),
        frame_bytes_to_storage = %describe(costs.frame_bytes_to_storage),
        frame_other_work = %describe(costs.frame_other_work),
        sensor_round = %describe(costs.sensor_round),
        audio_item = %describe(costs.audio_item),
        control_command = %describe(costs.control_command),
        "рекордер сцены: время потока записи (p50 / p95 / max, сумма, мс)"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_uses_nearest_rank_and_adds_the_total_per_phase() {
        let mut timings = StageTimings::default();
        // 20 замеров порта: 1..=19 мс и одна остановка 100 мс; капля — один замер.
        for millis in 1..=19 {
            timings.record(StagePhase::StageFrame, Duration::from_millis(millis));
        }
        timings.record(StagePhase::StageFrame, Duration::from_millis(100));
        timings.record(StagePhase::WriteBlob, Duration::from_millis(7));

        let costs = timings.into_costs();

        let port = costs.stage_frame.expect("порт измерен");
        assert_eq!(port.count, 20);
        assert_eq!(port.p50, Duration::from_millis(10));
        assert_eq!(port.p95, Duration::from_millis(19));
        assert_eq!(port.max, Duration::from_millis(100));
        assert_eq!(port.total, Duration::from_millis(190 + 100));
        assert_eq!(
            costs.write_blob.map(|summary| summary.p50),
            Some(Duration::from_millis(7))
        );
        assert_eq!(costs.wait_for_cell, None);
        assert_eq!(port.to_string(), "10.00 / 19.00 / 100.00, сумма 290.0 (n=20)");
    }

    #[test]
    fn a_frame_call_splits_into_storage_and_the_rest_without_overlap() {
        let mut timings = WriterTimings::default();
        timings.record_frame_call(Duration::from_millis(18), Duration::from_millis(14));
        // Приёмник не может отдать больше всего вызова: лишнее отрезается, остаток не уходит в минус.
        timings.record_frame_call(Duration::from_millis(5), Duration::from_millis(9));

        let costs = timings.into_costs();

        let call = costs.frame_call.expect("вызов измерен");
        let storage = costs.frame_bytes_to_storage.expect("накопитель измерен");
        let rest = costs.frame_other_work.expect("остаток измерен");
        assert_eq!(call.total, Duration::from_millis(23));
        assert_eq!(storage.total, Duration::from_millis(14 + 5));
        assert_eq!(rest.total, Duration::from_millis(4));
        assert_eq!(storage.total + rest.total, call.total, "фазы не пересекаются");
        assert_eq!(costs.sensor_round, None, "фаза без замеров — не нуль");
    }
}
