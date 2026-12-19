//! Итог работы рекордера за сцену: цена стадий по времени и счёт датчиков (sim-04, замер цены на телефоне).
//!
//! В отличие от [`crate::SceneSnapshot`] (живой снимок для экрана) отчёт существует только ПОСЛЕ остановки: потоки
//! рекордера копят замеры у себя без замков и отдают их при выходе, а читатель кольца датчика умирает вместе с
//! потоком записи. Поэтому отчёт приходит из [`crate::StoppedScene::run_report`], а не из снимка.
//!
//! Правило честности: «не измерено» и «ноль» — разные вещи. Фаза, у которой не было ни одного замера, — `None`;
//! датчик, которого сцена так и не начала читать, — [`SensorReading::NotRead`], а не нули.

use std::time::Duration;

use raw_series::scene::{SceneStream, SensorKind};

/// Сводка по одной фазе: сколько замеров и их распределение.
///
/// `total` нужна затем, что p50/p95/max не говорят, кто съел время стадии: стадию «съедает» тот, у кого больше всего
/// суммарного времени.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhaseSummary {
    /// Сколько замеров.
    pub count: usize,
    pub p50: Duration,
    pub p95: Duration,
    pub max: Duration,
    /// Сумма всех замеров.
    pub total: Duration,
}

/// Фазы стадии A (поток кадров одной камеры). Фазы не пересекаются: сумма — время кадра на этом потоке.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StageCosts {
    /// Порт чтения буфера + копия в ячейку + CRC32C, БЕЗ капли ответа камеры.
    pub stage_frame: Option<PhaseSummary>,
    /// Капля полного ответа камеры (`write_blob`: обход метаданных `ACameraMetadata`) на потоке кадров.
    pub write_blob: Option<PhaseSummary>,
    /// Ожидание свободной ячейки (пусто, пока накопитель успевает).
    pub wait_for_cell: Option<PhaseSummary>,
    /// Смена потока посреди сцены: описание новой камеры, новый сегмент, новые ячейки (один замер — одна смена).
    pub switch_stream: Option<PhaseSummary>,
}

/// Фазы стадии B (поток записи — единственный владелец писателя). Кадры и прочая работа этого потока считаются
/// отдельно, чтобы по цифрам было видно, кто съел время: накопитель или остальное.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WriterCosts {
    /// Вызов записи кадра целиком (байты, капля ответа, строка индекса, смена сегмента).
    pub frame_call: Option<PhaseSummary>,
    /// Из него — время вызовов `write` в файл кадров на накопитель (замер на самом приёмнике).
    pub frame_bytes_to_storage: Option<PhaseSummary>,
    /// Остаток вызова записи кадра: капля ответа в файл, строка индекса, открытие нового сегмента.
    pub frame_other_work: Option<PhaseSummary>,
    /// Круг датчиков: чтение колец и дописывание строк показаний и потерь (один замер — один круг, не показание).
    pub sensor_round: Option<PhaseSummary>,
    /// Один элемент звука (формат или блок отсчётов).
    pub audio_item: Option<PhaseSummary>,
    /// Прочие команды: смена потока, пауза, продолжение, строки описи памяти.
    pub control_command: Option<PhaseSummary>,
}

/// Цена рекордера по стадиям. Побочные потоки (`secondary`) есть только у сцены с двумя камерами.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RecorderCosts {
    pub main: StageCosts,
    /// `None` — второго потока в сцене не было.
    pub secondary: Option<StageCosts>,
    pub writer: WriterCosts,
}

impl RecorderCosts {
    /// Цена стадии A потока `stream`.
    pub fn stage(&self, stream: SceneStream) -> Option<&StageCosts> {
        match stream {
            SceneStream::Main => Some(&self.main),
            SceneStream::Secondary => self.secondary.as_ref(),
        }
    }
}

/// Что подписка платформы отбросила как не-число. Считает кольцо подписки с её старта (подписка своя на сцену).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubscriptionRejects {
    /// У источника нет подписки со своим кольцом (гироскоп и гравитация приложения идут через общие кольца, чьи
    /// счётчики живут с запуска приложения и к сцене не относятся).
    NoSubscription,
    /// Сколько отсчётов подписка отбросила из-за не-числа.
    NonFinite(u64),
}

/// Читался ли датчик в сцене. Сцена, кончившаяся раньше первого кадра, датчики читать не начинает.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensorReading {
    /// Чтение не начиналось: счёт ниже не имеет смысла (нулей нет, это «не читали»).
    NotRead,
    /// Читался; счёт ниже — за сцену.
    Read(SensorCount),
}

/// Счёт одного датчика за сцену по тому, что рекордер сам записал в сцену.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorCount {
    /// Показаний записано в файл датчика.
    pub samples_recorded: u64,
    /// Показаний потеряно (кольцо обогнало читателя), по названному числу в строках потерь.
    pub samples_lost: u64,
    /// Строк потерь.
    pub loss_events: u64,
    /// Показаний, которые писатель отверг или рекордер не смог перевести в формат сцены.
    pub samples_rejected: u64,
    pub subscription_rejects: SubscriptionRejects,
}

/// Датчик сцены в итоге рекордера.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensorOutcome {
    /// Имя датчика из описания сцены.
    pub name: String,
    pub kind: SensorKind,
    pub reading: SensorReading,
}

/// Итог работы рекордера, доступный после остановки сцены.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RecorderRunReport {
    pub costs: RecorderCosts,
    /// Датчики в порядке открытия в сцене.
    pub sensors: Vec<SensorOutcome>,
}
