//! План пула буферов: сколько `maxImages` нужно `AImageReader`, чтобы ни один потребитель
//! не остался без буфера, а HAL — без свободного места (инвариант 3 README).

use serde::Serialize;

use crate::config::VideoQueueDemand;
use crate::stream::StreamEpoch;

/// Из чего складывается пул. Каждое слагаемое — буферы, которые одновременно могут быть
/// «на руках» у этой части системы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PoolPlan {
    /// Ячейки видоискателя (`max(1, viewfinder_jitter_buffer.max_queued)` — верхняя граница обеих
    /// политик, переключаемых на ходу) + кадры у потока рендера (`viewfinder_render_holds`).
    /// См. `RawFrameStreamConfig::viewfinder_pool_cells`.
    pub viewfinder: u32,
    /// Кадры, ждущие пару (`max_pending_frames`).
    pub pending_pairs: u32,
    /// Кольцо снимков: `min(бюджет / размер кадра, потолок)`; 0 — выключено.
    pub snapshot_ring: u32,
    /// Доли кадров, выданные снимкам (`snapshot_capture_holds`): снимок держит буфер камеры,
    /// пока GPU не скопирует кадр (≈ 1–2 кадра), и может пережить вытеснение кадра из кольца.
    /// Считается только при включённом кольце (`snapshot_ring > 0`).
    pub snapshot_capture_holds: u32,
    /// Очереди потребителей «ни одного молча»: сумма по подключённым потребителям
    /// `queue_depth + held_by_consumer` (глубина очереди плюс кадры, которые потребитель держит
    /// вынутыми из очереди). Считается и при выключенном приёме: пул фиксируется на `begin_stream`,
    /// а приём можно включить в любой момент. Подключение и отключение потребителя меняют это
    /// слагаемое со следующего `begin_stream`.
    pub lossless: u32,
    /// Запас (`pool_slack`).
    pub slack: u32,
    /// Запас кадров в пуле для look-ahead очереди видеостабилизации (`video_look_ahead_frames`).
    pub video_look_ahead: u32,
    /// Кадры, которые взведённый видеопуть держит до сигнала GPU сверх ячеек видоискателя
    /// (`video_in_flight_frames`): шаги в полёте. Без них при `EveryFrame` пул заканчивается раньше, чем
    /// освобождается первый шаг, и камера голодает (`dropped_pool_exhausted`).
    pub video_in_flight: u32,
    /// Ячейки очереди видеопути сверх ячеек фото-буфера, входящих в `viewfinder` (`video_queue_depth_frames` минус
    /// `max_queued`, только при заказанной глубокой очереди): кадры камеры ждут, пока поток рендера занят.
    pub video_queue: u32,
}

/// Сколько кадров пула нужно взведённому видеопути сверх обычного видоискателя. Задаётся ПРИ ВЗВОДЕ из
/// спецификации записи (не из глобального конфига): память держит только запись, видоискатель без записи
/// платит прежнюю цену. Вступает в силу со следующего `begin_stream`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct VideoPoolDemand {
    /// Глубина look-ahead стабилизатора: кадры, пока ждут своей очереди.
    pub look_ahead_frames: u32,
    /// Шаги в полёте: кадры, чьи буферы держит GPU до сигнала (слоты шагов + запас).
    pub in_flight_frames: u32,
    /// Какую очередь видоискателя заказывает запись (глубина видеопути растит пул на `video_queue`).
    pub queue: VideoQueueDemand,
}

impl PoolPlan {
    /// Сколько буферов снимки держат сверх самого кольца: без кольца снимков нет — 0.
    pub fn effective_snapshot_capture_holds(&self) -> u32 {
        if self.snapshot_ring == 0 {
            0
        } else {
            self.snapshot_capture_holds
        }
    }

    /// `maxImages` для `AImageReader`: сумма всех слагаемых (удержания снимков — только при кольце).
    pub fn reader_max_images(&self) -> u32 {
        self.viewfinder
            + self.pending_pairs
            + self.snapshot_ring
            + self.effective_snapshot_capture_holds()
            + self.lossless
            + self.slack
            + self.video_look_ahead
            + self.video_in_flight
            + self.video_queue
    }
}

/// Пул `AImageReader`, из которого пришёл кадр: эпоха потока и сколько буферов reader может держать живыми.
///
/// Зачем он лизингу. Потребитель, который держит что-то на каждый буфер камеры (рендер — импорты в Vulkan), обязан
/// знать, сколько РАЗНЫХ буферов будет гонять камера, иначе его кэш окажется меньше пула и каждый кадр придётся
/// строить заново. Размер пула принадлежит потоку (`PoolPlan` посчитан при начале эпохи и ушёл в `maxImages`), поэтому
/// поток сам кладёт его в каждый лизинг: потребитель не угадывает число и не копирует формулу плана, а берёт факт
/// у кадра, который собирается импортировать. Смена эпохи (новый reader, обмен с тёплой) меняет и значение,
/// и потребитель «следует» за ним без отдельной команды.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ReaderPool {
    epoch: StreamEpoch,
    max_images: u32,
    /// Сколько из `max_images` отведено очередям «ни одного молча». Служебный факт хаба, в отчёты не идёт.
    #[serde(skip)]
    lossless_slots: u32,
}

impl ReaderPool {
    /// Пул эпохи `epoch`, созданный по плану `plan` (тот же план, что ушёл в `maxImages` reader-а).
    pub(crate) fn of_plan(epoch: StreamEpoch, plan: &PoolPlan) -> Self {
        Self {
            epoch,
            max_images: plan.reader_max_images(),
            lossless_slots: plan.lossless,
        }
    }

    /// Хватает ли в этом пуле места очередям, которым сейчас нужно `slots` буферов.
    pub(crate) fn has_room_for_lossless(&self, slots: usize) -> bool {
        usize::try_from(self.lossless_slots).unwrap_or(usize::MAX) >= slots
    }

    /// Эпоха потока, которой принадлежит reader: смена эпохи — новые буферы, старые в кэше потребителя устарели.
    pub fn epoch(&self) -> StreamEpoch {
        self.epoch
    }

    /// `maxImages` reader-а: верхняя граница числа разных буферов, которые камера гоняет по кругу.
    pub fn max_images(&self) -> u32 {
        self.max_images
    }
}
