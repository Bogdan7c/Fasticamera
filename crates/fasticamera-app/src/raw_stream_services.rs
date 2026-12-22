//! Что сценарии знают о потоке RAW-кадров: счётчики, план пула, рубильник пробы CPU, часы.
//!
//! Composition root создаёт ОДИН `RawFrameStream` и раздаёт его концы: `producer()` — камере,
//! `viewfinder()` — рендеру. Сценариям нужен четвёртый, наблюдательный вход — этот сервис. Он даёт
//! намерения («сними счётчики», «взведи пробу»), а не сам поток: сценарии не могут ни выдать
//! кадры, ни вернуть их.
//!
//! Все источники нейтральны к платформе: на телефоне за ними стоят `RawFrameStream`, проба
//! `camera-android` и системные часы, в тестах — fake-объекты.

use std::sync::Arc;

use camera_android::{CpuAccessProbe, CpuProbeMode};
use raw_frame_stream::{
    HubLockCounters, PoolPlan, RawFrameStream, RawFrameStreamConfig, RawFrameStreamConfigError, RawStreamCounters,
    VideoPoolDemand, ViewfinderPacing, ViewfinderPacingSwitch,
};

use shell_contract::time_source::TimeReadError;

use crate::clock_offset::{ClockOffset, ClockOffsetSource, PortClocks};
use crate::viewfinder_pacing_control::{
    LocalPacing, LocalVideoPoolDemand, PacingClaim, VideoPoolDemandControl, ViewfinderPacingControl,
};

/// Откуда берутся счётчики потока кадров (на телефоне — `RawFrameStream`, в тестах — fake).
pub trait RawStreamCounterSource: Send + Sync {
    fn counters(&self) -> RawStreamCounters;

    /// Замеры замка хаба: сколько ждали и держали камера и остальные (E101). Накопительные: цену окна даёт разность.
    fn hub_lock_counters(&self) -> HubLockCounters;
}

impl RawStreamCounterSource for RawFrameStream {
    fn counters(&self) -> RawStreamCounters {
        RawFrameStream::counters(self)
    }

    fn hub_lock_counters(&self) -> HubLockCounters {
        RawFrameStream::hub_lock_counters(self)
    }
}

/// Источник счётчиков, когда потока нет (сборка без камеры): всегда нули.
#[derive(Debug, Clone, Copy, Default)]
struct NoStreamCounters;

impl RawStreamCounterSource for NoStreamCounters {
    fn counters(&self) -> RawStreamCounters {
        RawStreamCounters::default()
    }

    fn hub_lock_counters(&self) -> HubLockCounters {
        HubLockCounters::default()
    }
}

/// Наблюдательные сервисы потока кадров. Дёшево клонируется.
#[derive(Clone)]
pub struct RawStreamServices {
    counters: Arc<dyn RawStreamCounterSource>,
    cpu_probe: CpuAccessProbe,
    clocks: Arc<dyn ClockOffsetSource>,
    /// Конфиг потока: из него считается потолок плана пула (`pool_plan_upper_bound`).
    stream_config: RawFrameStreamConfig,
    /// Переключатель политики подачи кадров видоискателя (решение 53).
    pacing: Arc<dyn ViewfinderPacingControl>,
    /// Политика, действовавшая до вмешательства сценария (общая на клоны сервиса).
    pacing_claim: Arc<PacingClaim>,
    /// Переключатель потребности пула взведённого видеопути (look-ahead и шаги в полёте).
    video_pool_demand: Arc<dyn VideoPoolDemandControl>,
}

impl RawStreamServices {
    pub fn new(
        counters: Arc<dyn RawStreamCounterSource>,
        cpu_probe: CpuAccessProbe,
        clocks: Arc<dyn ClockOffsetSource>,
        stream_config: RawFrameStreamConfig,
    ) -> Self {
        // Пока не подключён живой поток, политика — локальная, стартует со значения из конфига.
        let pacing = Arc::new(LocalPacing::new(stream_config.viewfinder_pacing));
        let video_pool_demand = Arc::new(LocalVideoPoolDemand::new(VideoPoolDemand {
            look_ahead_frames: stream_config.video_look_ahead_frames,
            in_flight_frames: stream_config.video_in_flight_frames,
            queue: stream_config.video_queue_demand,
        }));
        Self {
            counters,
            cpu_probe,
            clocks,
            stream_config,
            pacing,
            pacing_claim: Arc::default(),
            video_pool_demand,
        }
    }

    /// Подключает настоящий переключатель политики (composition root: живой `RawFrameStream`).
    pub fn with_pacing_control(mut self, pacing: Arc<dyn ViewfinderPacingControl>) -> Self {
        self.pacing = pacing;
        self
    }

    /// Подключает переключатель потребности пула видеопути (composition root: живой `RawFrameStream`).
    pub fn with_video_pool_demand_control(mut self, control: Arc<dyn VideoPoolDemandControl>) -> Self {
        self.video_pool_demand = control;
        self
    }

    /// Возвращает ручку потребности пула видеопути для `ProductVideoRecorder` (единственного владельца взвода).
    pub fn video_pool_demand_control(&self) -> Arc<dyn VideoPoolDemandControl> {
        Arc::clone(&self.video_pool_demand)
    }

    /// Стенд: задаёт потребность пула видеопути до начала потока (сценарии пред-размеривают пул под запись).
    /// Продуктовый путь делает это только через взвод.
    pub fn set_video_pool_demand(&self, demand: VideoPoolDemand) -> Result<(), RawFrameStreamConfigError> {
        self.video_pool_demand.set_video_pool_demand(demand)
    }

    /// Действующая политика подачи кадров видоискателя.
    pub fn viewfinder_pacing(&self) -> ViewfinderPacing {
        self.pacing.pacing()
    }

    /// Сценарий: подать кадры видоискателя этой политикой. Исходная политика запоминается один раз
    /// и возвращается [`RawStreamServices::restore_viewfinder_pacing_after_scenario`] при любом конце сценария.
    pub fn set_viewfinder_pacing_for_scenario(&self, pacing: ViewfinderPacing) -> ViewfinderPacingSwitch {
        self.pacing_claim.remember_original(self.pacing.pacing());
        self.pacing.switch_to(pacing)
    }

    /// Конец сценария: вернуть политику, бывшую до него. `None` — сценарий политику не трогал.
    /// Вызывает только `CameraServices::scenario_ended`.
    pub fn restore_viewfinder_pacing_after_scenario(&self) -> Option<ViewfinderPacingSwitch> {
        let original = self.pacing_claim.take_original()?;
        Some(self.pacing.switch_to(original))
    }

    /// Сервис без живого потока: счётчики нулевые, проба выключена и никому не подключена.
    /// Для сборок без камеры и тестов, которым поток не нужен.
    pub fn detached() -> Self {
        Self::detached_with(RawFrameStreamConfig::default())
    }

    /// То же, что [`RawStreamServices::detached`], но с заданным конфигом потока.
    pub fn detached_with(stream_config: RawFrameStreamConfig) -> Self {
        Self::new(
            Arc::new(NoStreamCounters),
            CpuAccessProbe::disarmed(),
            Arc::new(PortClocks::system()),
            stream_config,
        )
    }

    /// Накопительные счётчики потока кадров.
    pub fn counters(&self) -> RawStreamCounters {
        self.counters.counters()
    }

    /// Накопительные замеры замка хаба потока кадров (ожидание и удержание у камеры и у остальных).
    pub fn hub_lock_counters(&self) -> HubLockCounters {
        self.counters.hub_lock_counters()
    }

    /// Потолок плана пула, который бэкенд может выбрать при конфигурации потока.
    ///
    /// Точный план зависит от размера кадра (кольцо снимков = `min(бюджет / размер, потолок)`),
    /// которого сервис не знает, поэтому кольцо берётся по верхней оценке: нулевой бюджет — кольца
    /// нет, иначе потолок числа кадров. Очереди «ни одного молча» сейчас не подключаются (0).
    /// Сверка «кадров на руках не больше плана» с верхней оценкой не даёт ложных провалов и всё
    /// равно ловит утечку: утёкший лизинг растёт без предела.
    ///
    /// Видеозапас (look-ahead, шаги в полёте) здесь берётся из СТАТИЧЕСКОГО конфига потока, а не из потребности,
    /// которую взвод поставил живому потоку (`set_video_pool_demand`): оценка не учитывает пул, выросший на записи.
    /// Сейчас её читают только тесты проводки; сверять живой пул записи с ней нельзя.
    pub fn pool_plan_upper_bound(&self) -> PoolPlan {
        let config = &self.stream_config;
        PoolPlan {
            viewfinder: config.viewfinder_pool_cells(),
            pending_pairs: config.max_pending_frames,
            snapshot_ring: if config.snapshot_ring_budget_bytes == 0 {
                0
            } else {
                config.snapshot_ring_max_frames
            },
            // Удержания снимков считаются только при включённом кольце (`reader_max_images` это учитывает).
            snapshot_capture_holds: config.snapshot_capture_holds,
            lossless: 0,
            slack: config.pool_slack,
            video_look_ahead: config.video_look_ahead_frames,
            video_in_flight: config.video_in_flight_frames,
            video_queue: config
                .every_frame_queue_cells()
                .saturating_sub(config.viewfinder_jitter_buffer.max_queued.max(1)),
        }
    }

    /// Взводит отладочную пробу CPU-доступа. Включать ДО конфигурации сессии: usage читателя
    /// выбирается при его создании.
    pub fn arm_cpu_probe(&self) {
        self.cpu_probe.arm_copy_first_row();
    }

    /// Выключает пробу. Безопасно вызывать сколько угодно раз.
    pub fn disarm_cpu_probe(&self) {
        self.cpu_probe.disarm();
    }

    pub fn cpu_probe_mode(&self) -> CpuProbeMode {
        self.cpu_probe.mode()
    }

    /// Свежее смещение `BOOTTIME - MONOTONIC` для перевода моментов показа в шкалу сенсора.
    pub fn sample_clock_offset(&self) -> Result<ClockOffset, TimeReadError> {
        self.clocks.sample_offset()
    }
}

#[cfg(test)]
#[path = "raw_stream_services_tests.rs"]
mod tests;
