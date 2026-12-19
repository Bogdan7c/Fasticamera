//! Цена рекордера сцены в строке результата: время стадий по фазам и счёт датчиков (sim-04).
//!
//! Данные берутся из итога закрытия сцены ([`SceneClosingReport`]), который служба сцены оставляет при закрытии.
//! Здесь они только переводятся в вид строки результата: миллисекунды, понятные имена, «не читали» отдельно от нулей.
//! Чистая функция [`RecorderCostReport::of`] — поэтому всё проверяется юнит-тестами на искусственных данных.
//!
//! Правило честности: фаза без замеров и датчик, которого сцена не читала, в отчёте названы (`null` / `not_read`),
//! а не заменены нулём.

use std::time::Duration;

use raw_series::scene::SensorKind;
use raw_series_recorder::{
    PhaseSummary, RecorderCosts, RecorderRunReport, SensorCount, SensorOutcome, SensorReading, StageCosts,
    SubscriptionRejects, WriterCosts,
};
use serde::Serialize;

use crate::scene_recording::{RecorderClosing, SceneClosingReport};

/// Сводка одной фазы, мс. `total_ms` нужна затем, что по p50/p95/max не видно, кто съел время стадии.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct PhaseMs {
    pub count: u64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub max_ms: f64,
    pub total_ms: f64,
}

impl PhaseMs {
    fn of(summary: PhaseSummary) -> Self {
        Self {
            count: summary.count as u64,
            p50_ms: round_ms(summary.p50),
            p95_ms: round_ms(summary.p95),
            max_ms: round_ms(summary.max),
            total_ms: round_ms(summary.total),
        }
    }
}

/// Фазы стадии A одного потока кадров. `None` — фаза ни разу не измерена (не «ноль»).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StageCostMs {
    /// Порт чтения буфера, копия в ячейку и CRC32C (без капли ответа камеры).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_frame: Option<PhaseMs>,
    /// Капля полного ответа камеры (`write_blob`) на потоке кадров.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub write_blob: Option<PhaseMs>,
    /// Ожидание свободной ячейки: не пусто только когда накопитель не успевал.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_for_cell: Option<PhaseMs>,
    /// Смена потока посреди сцены (переворот, объектив): один замер на смену; нет смен — нет и поля.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub switch_stream: Option<PhaseMs>,
}

impl StageCostMs {
    fn of(costs: &StageCosts) -> Self {
        Self {
            stage_frame: costs.stage_frame.map(PhaseMs::of),
            write_blob: costs.write_blob.map(PhaseMs::of),
            wait_for_cell: costs.wait_for_cell.map(PhaseMs::of),
            switch_stream: costs.switch_stream.map(PhaseMs::of),
        }
    }
}

/// Фазы потока записи. Время записи байтов кадра на накопитель отделено от прочей работы писателя.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct WriterCostMs {
    /// Вызов записи кадра целиком.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_call: Option<PhaseMs>,
    /// Из него: байты кадра на накопитель (время вызовов `write` приёмника).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_bytes_to_storage: Option<PhaseMs>,
    /// Остаток вызова: капля ответа в файл, строка индекса, новый сегмент.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_other_work: Option<PhaseMs>,
    /// Круг датчиков (чтение колец, строки показаний и потерь); замер — на круг, не на показание.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sensor_round: Option<PhaseMs>,
    /// Один элемент звука.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_item: Option<PhaseMs>,
    /// Смена потока, пауза, продолжение, строка описи памяти.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub control_command: Option<PhaseMs>,
}

impl WriterCostMs {
    fn of(costs: &WriterCosts) -> Self {
        Self {
            frame_call: costs.frame_call.map(PhaseMs::of),
            frame_bytes_to_storage: costs.frame_bytes_to_storage.map(PhaseMs::of),
            frame_other_work: costs.frame_other_work.map(PhaseMs::of),
            sensor_round: costs.sensor_round.map(PhaseMs::of),
            audio_item: costs.audio_item.map(PhaseMs::of),
            control_command: costs.control_command.map(PhaseMs::of),
        }
    }
}

/// Цена по стадиям.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct StagesCostMs {
    pub main: StageCostMs,
    /// Вторая камера; нет ключа — второго потока в сцене не было.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secondary: Option<StageCostMs>,
    pub writer: WriterCostMs,
}

impl StagesCostMs {
    fn of(costs: &RecorderCosts) -> Self {
        Self {
            main: StageCostMs::of(&costs.main),
            secondary: costs.secondary.as_ref().map(StageCostMs::of),
            writer: WriterCostMs::of(&costs.writer),
        }
    }
}

/// Датчик глазами рекордера: что он записал и что отбросил.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SensorReadingReport {
    /// Сцена кончилась раньше начала чтения датчиков: числа не нули, а «не читали».
    NotRead,
    Read {
        samples_recorded: u64,
        samples_lost: u64,
        loss_events: u64,
        /// Отвергнуто писателем или не переведено в формат сцены.
        samples_rejected: u64,
        /// Не-числа, которые отбросила подписка платформы; нет ключа — у датчика нет своей подписки (общие кольца
        /// приложения считают за всю жизнь приложения, к сцене это не относится).
        #[serde(skip_serializing_if = "Option::is_none")]
        subscription_non_finite: Option<u64>,
    },
}

/// Один датчик в цене рекордера.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecorderSensorReport {
    pub name: String,
    pub kind: SensorKind,
    #[serde(flatten)]
    pub reading: SensorReadingReport,
}

impl RecorderSensorReport {
    fn of(outcome: &SensorOutcome) -> Self {
        let reading = match outcome.reading {
            SensorReading::NotRead => SensorReadingReport::NotRead,
            SensorReading::Read(count) => read_report(count),
        };
        Self {
            name: outcome.name.clone(),
            kind: outcome.kind,
            reading,
        }
    }
}

fn read_report(count: SensorCount) -> SensorReadingReport {
    SensorReadingReport::Read {
        samples_recorded: count.samples_recorded,
        samples_lost: count.samples_lost,
        loss_events: count.loss_events,
        samples_rejected: count.samples_rejected,
        subscription_non_finite: match count.subscription_rejects {
            SubscriptionRejects::NoSubscription => None,
            SubscriptionRejects::NonFinite(rejected) => Some(rejected),
        },
    }
}

/// Счётчики случаев, которые сцену не кончают, но о которых нельзя молчать.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RecorderCountersReport {
    pub frames_without_full_result: u64,
    pub frames_dropped_while_paused: u64,
    pub frames_discarded_on_stream_change: u64,
    pub stream_changes: u64,
    pub staging_cells_reallocated: u64,
    pub sensor_samples_rejected: u64,
    pub audio_items_rejected: u64,
    pub memory_rows_rejected: u64,
}

/// Цена рекордера за сцену.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecorderCostReport {
    pub stages: StagesCostMs,
    pub sensors: Vec<RecorderSensorReport>,
    pub counters: RecorderCountersReport,
    /// Сколько занял `stop` рекордера (остановка потоков, последний круг датчиков), мс.
    pub stop_ms: f64,
    /// Сколько занял `finish` (печати файлов, сброс на носитель, манифест), мс.
    pub finish_ms: f64,
}

impl RecorderCostReport {
    /// Цена из итога закрытия; `None` — рекордер потерян (писатель упал), цены у него нет.
    pub fn of(closing: &SceneClosingReport) -> Option<Self> {
        let RecorderClosing::Stopped { snapshot, run } = &closing.recorder else {
            return None;
        };
        let RecorderRunReport { costs, sensors } = run.as_ref();
        let counters = snapshot.counters;
        Some(Self {
            stages: StagesCostMs::of(costs),
            sensors: sensors.iter().map(RecorderSensorReport::of).collect(),
            counters: RecorderCountersReport {
                frames_without_full_result: counters.frames_without_full_result,
                frames_dropped_while_paused: counters.frames_dropped_while_paused,
                frames_discarded_on_stream_change: counters.frames_discarded_on_stream_change,
                stream_changes: counters.stream_changes,
                staging_cells_reallocated: counters.staging_cells_reallocated,
                sensor_samples_rejected: counters.sensor_samples_rejected,
                audio_items_rejected: counters.audio_items_rejected,
                memory_rows_rejected: counters.memory_rows_rejected,
            },
            stop_ms: round_ms(closing.stop_duration),
            finish_ms: round_ms(closing.finish_duration),
        })
    }
}

/// Миллисекунды с двумя знаками.
fn round_ms(spent: Duration) -> f64 {
    (spent.as_nanos() as f64 / 10_000.0).round() / 100.0
}

#[cfg(test)]
#[path = "raw_scene_recorder_cost_tests.rs"]
mod tests;
