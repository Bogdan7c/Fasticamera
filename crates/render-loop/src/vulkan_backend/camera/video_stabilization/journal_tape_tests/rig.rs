//! Стенд тестов ленты журнала: сценарий «гироскоп в кольце → кадры → файл журнала».

use std::num::NonZeroUsize;
use std::sync::atomic::AtomicU64;

use frame_journal::{JournalDesired, JournalLayer, LayerSet, WarpGridDetail};
use shell_contract::gravity::{GravitySlot, GravitySubscription, GravityVector};
use shell_contract::motion::{AngularVelocity, GyroRequest, GyroSample, OrientationSubscription, SensorSourceError};
use video_stabilization::{LongMemoryWords, StabilizerConfigSpec};

use super::super::tests::{TrackedLease, chain_spec_for, meta_at};
use super::super::*;
use super::InjectedRejection;
use crate::vulkan_backend::camera::journal::stabilization::{SharedGyroCursor, StabilizerInstance};
use crate::vulkan_backend::camera::journal::test_probe::{JournalFile, JournalProbe};

/// Номер экземпляра, под которым стенд подключает журнал.
pub(super) const INSTANCE: u32 = 7;
/// Ёмкость кольца гироскопа стенда по умолчанию: хватает на весь сценарий без вытеснения.
pub(super) const DEFAULT_RING_CAPACITY: usize = 8192;
/// Период гироскопа 400 Гц, нс.
pub(super) const GYRO_PERIOD_NS: i64 = 2_500_000;
/// Номер кадра в потоке камеры у входного кадра `index` (нарочно не равен внутреннему `frame_id`).
pub(super) fn sequence_of(index: usize) -> u64 {
    500 + index as u64
}

/// Метка сенсора входного кадра `index`.
pub(super) fn frame_ts(index: usize) -> i64 {
    (index as i64 + 1) * 16_666_667
}

/// Отсчёт гироскопа номер `index`: значения различимы по номеру, поэтому дубль или подмена видны в файле.
pub(super) fn gyro_sample(index: i64) -> GyroSample {
    let phase = index as f32 * 0.37;
    GyroSample {
        time: BoottimeNanos::from_nanos(index * GYRO_PERIOD_NS),
        velocity: AngularVelocity {
            x_rad_per_s: 0.8 * phase.sin() + index as f32 * 1e-4,
            y_rad_per_s: 0.6 * (phase * 1.3).cos(),
            z_rad_per_s: 0.2 * phase.sin(),
        },
    }
}

/// Источник датчиков без своего гироскопа: гравитацию отдаёт общий ящик, гироскоп — кольцо стенда.
struct GravityOnlySource {
    gravity: Arc<GravitySlot>,
}

impl MotionSource for GravityOnlySource {
    fn start_gyro(&self, _request: GyroRequest) -> Result<GyroSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "gyro" })
    }

    fn start_orientation(&self) -> Result<OrientationSubscription, SensorSourceError> {
        Err(SensorSourceError::SensorAbsent { sensor: "orientation" })
    }

    fn start_gravity(&self) -> Result<GravitySubscription, SensorSourceError> {
        Ok(GravitySubscription::new(Arc::clone(&self.gravity), Box::new(())))
    }
}

/// Показание гравитации телефона, наклонённого на ~80° вокруг оптической оси (упирает выравнивание горизонта).
pub(super) fn tilted_gravity() -> GravitySample {
    GravitySample {
        time: BoottimeNanos::from_nanos(0),
        vector: GravityVector {
            x: 9.66,
            y: 1.70,
            z: 0.0,
        },
    }
}

/// Режим `Action`, глубина look-ahead 3, без горизонта.
pub(super) fn action_config() -> VideoStabilizationAttachConfig {
    VideoStabilizationAttachConfig {
        mode: StabilizationMode::Action,
        look_ahead_frames: 3,
        horizon_behavior: HorizonBehavior::Disabled,
        ois_mode: OisCompensationMode::HybridWithOis,
        horizon_crop_policy: video_stabilization::HorizonLevelingCropPolicy::NoUpscale,
        ..Default::default()
    }
}

/// Режим `Horizon` с выравниванием.
pub(super) fn horizon_config() -> VideoStabilizationAttachConfig {
    VideoStabilizationAttachConfig {
        mode: StabilizationMode::Horizon,
        horizon_behavior: HorizonBehavior::Leveling,
        ..action_config()
    }
}

/// Слои журнала: только «Stabilization & Gyro».
pub(super) fn stabilization_layer() -> LayerSet {
    LayerSet::empty().with(JournalLayer::Stabilization)
}

/// Пустой лизинг кадра `index`.
pub(super) fn lease(index: usize) -> TrackedLease {
    TrackedLease {
        frame_seq: index as u64,
        rendered: Arc::new(AtomicU64::new(0)),
        released_unused: Arc::new(AtomicU64::new(0)),
        finished: false,
    }
}

/// Паспорт входного кадра `index` с различимым номером кадра потока.
pub(super) fn meta_of(index: usize) -> StabilizerFrameMeta {
    StabilizerFrameMeta {
        sequence: camera_contract::frame_passport::FrameSequence(sequence_of(index)),
        ..meta_at(frame_ts(index))
    }
}

/// Как гироскоп попадает в кольцо.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RingFill {
    /// Всё сразу, до первого кадра.
    Upfront,
    /// По ходу: перед кадром `i` — отсчёты до его метки + 20 мс; остальное окно приходит позже, как у живого датчика.
    Progressive,
}

/// Сценарий: что подаём стабилизатору и что включено в журнале.
pub(super) struct Scenario {
    pub config: VideoStabilizationAttachConfig,
    pub layers: LayerSet,
    pub full_grid: bool,
    pub frames: usize,
    pub fill: RingFill,
    /// Отсчёты гироскопа с временем внутри этих отрезков (нс, границы включены) в кольцо не попадают.
    pub holes: Vec<(i64, i64)>,
    /// Кадр `index` проходит с принудительным ранним выходом.
    pub rejection_at: Option<(usize, InjectedRejection)>,
    pub gravity: Option<GravitySample>,
    pub lens_echo: LensResultEcho,
    pub plan_source_crop: Option<PixelRect>,
    /// Выдержка и перекос затвора в паспорте кадра `index` (`None` — паспорт значения не принёс).
    pub passport_timing: fn(usize) -> (Option<Duration>, Option<Duration>),
    /// Журнал подключён к стабилизатору (`false` — стабилизатор без журнала, как до сессии 03).
    pub journal_attached: bool,
    /// Профиль устройства стабилизатора; `None` — профиля нет и геометрия придумывается.
    pub motion_profile: Option<Arc<camera_motion::DeviceMotionProfile>>,
    /// Сколько отсчётов держит кольцо гироскопа (малое кольцо вытесняет начало окон кадров).
    pub ring_capacity: usize,
}

impl Scenario {
    pub fn new(frames: usize) -> Self {
        Self {
            config: action_config(),
            layers: stabilization_layer(),
            full_grid: false,
            frames,
            fill: RingFill::Progressive,
            holes: Vec::new(),
            rejection_at: None,
            gravity: None,
            lens_echo: LensResultEcho::UNREPORTED,
            plan_source_crop: None,
            passport_timing: |_| (Some(Duration::from_millis(8)), Some(Duration::from_millis(12))),
            journal_attached: true,
            motion_profile: None,
            ring_capacity: DEFAULT_RING_CAPACITY,
        }
    }

    pub fn desired(&self) -> JournalDesired {
        let detail = if self.full_grid {
            WarpGridDetail::Full
        } else {
            WarpGridDetail::SummaryOnly
        };
        JournalDesired::enabled(self.layers).with_warp_grid(detail)
    }

    /// Гироскоп 400 Гц на всё время сценария (с запасом на окно последнего кадра), за вычетом дыр.
    fn gyro_for_scenario(&self) -> Vec<GyroSample> {
        let last_ns = frame_ts(self.frames) + 120_000_000;
        (0..=last_ns / GYRO_PERIOD_NS)
            .filter(|index| {
                let time_ns = index * GYRO_PERIOD_NS;
                !self.holes.iter().any(|(from, to)| (*from..=*to).contains(&time_ns))
            })
            .map(gyro_sample)
            .collect()
    }

    /// Прогоняет сценарий: создаёт стабилизатор с журналом, подаёт кадры, закрывает файл и читает его.
    pub fn run(self) -> Outcome {
        let mut rig = self.start();
        rig.feed_all_frames();
        rig.finish()
    }

    /// Создаёт стенд без подачи кадров (для тестов, которым нужны шаги между кадрами).
    pub fn start(self) -> Rig {
        let probe = JournalProbe::recording_with("stabilization-tape", self.desired(), JournalProbe::quick_config());
        let ring = Arc::new(MotionRing::new(NonZeroUsize::new(self.ring_capacity).unwrap()));
        let gravity_slot = Arc::new(GravitySlot::new());
        if let Some(sample) = self.gravity {
            gravity_slot.publish(sample);
        }
        let source: Option<Arc<dyn MotionSource>> = self.gravity.map(|_| {
            Arc::new(GravityOnlySource {
                gravity: Arc::clone(&gravity_slot),
            }) as Arc<dyn MotionSource>
        });
        let mut core = StabilizerCore::<TrackedLease>::new(
            self.config,
            chain_spec_for(&self.config),
            source,
            Some(Arc::clone(&ring)),
            self.motion_profile.clone(),
            ActiveWarpGridSlot::default(),
        )
        .unwrap();
        if self.journal_attached {
            core = core.with_journal(
                probe.sink(),
                StabilizerInstance::numbered(INSTANCE),
                SharedGyroCursor::default(),
            );
        }
        let pending_gyro = self.gyro_for_scenario();
        Rig {
            scenario: self,
            core,
            probe,
            ring,
            pending_gyro: pending_gyro.into_iter().collect(),
            fed_gyro: Vec::new(),
            next_frame: 0,
            grids: Vec::new(),
        }
    }
}

/// Кадр, вышедший из стабилизатора: от какого входного кадра и какая сетка ушла в шейдер.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct DeliveredFrame {
    /// Индекс ВХОДНОГО кадра, чей лизинг вышел.
    pub input_index: usize,
    /// Узлы сетки, ушедшей в шейдер.
    pub shader_uv: Vec<[f32; 2]>,
}

/// Идущий сценарий.
pub(super) struct Rig {
    pub scenario: Scenario,
    pub core: StabilizerCore<TrackedLease>,
    pub probe: JournalProbe,
    pub ring: Arc<MotionRing>,
    pending_gyro: std::collections::VecDeque<GyroSample>,
    /// Всё, что уже лежало в кольце (для замены кольца на свежее с той же историей датчика).
    fed_gyro: Vec<GyroSample>,
    pub next_frame: usize,
    pub grids: Vec<DeliveredFrame>,
}

impl Rig {
    /// Кладёт в кольцо отсчёты с временем не позже `until_ns` (по порядку).
    pub fn feed_gyro_until(&mut self, until_ns: i64) {
        while self
            .pending_gyro
            .front()
            .is_some_and(|sample| sample.time.as_nanos() <= until_ns)
        {
            let sample = self.pending_gyro.pop_front().unwrap();
            self.fed_gyro.push(sample);
            self.ring.push(sample);
        }
    }

    /// Подаёт следующий кадр сценария.
    pub fn feed_next_frame(&mut self) {
        let index = self.next_frame;
        self.next_frame += 1;
        match self.scenario.fill {
            RingFill::Upfront => self.feed_gyro_until(i64::MAX),
            RingFill::Progressive => self.feed_gyro_until(frame_ts(index) + 20_000_000),
        }
        let rejection = self
            .scenario
            .rejection_at
            .filter(|(at, _)| *at == index)
            .map(|(_, kind)| kind);
        self.core.injected_rejection = rejection;
        let (exposure, readout_skew) = (self.scenario.passport_timing)(index);
        let meta = StabilizerFrameMeta {
            exposure,
            readout_skew,
            lens_echo: self.scenario.lens_echo,
            plan_source_crop: self.scenario.plan_source_crop,
            ..meta_of(index)
        };
        if let StabilizeIngest::Ready { lease, warp_grid, .. } = self.core.ingest_frame(lease(index), &meta, None) {
            if let Some(grid) = warp_grid {
                self.grids.push(DeliveredFrame {
                    input_index: usize::try_from(lease.frame_seq).unwrap(),
                    shader_uv: grid.nodes_valid_uv().to_vec(),
                });
            }
            lease.finish_render();
        }
        self.core.injected_rejection = None;
    }

    /// Заменяет кольцо стабилизатора свежим с той же историей датчика (как смена кольца шумодава на кольцо
    /// стабилизатора: другой объект, та же шкала времени и те же отсчёты).
    pub fn switch_to_fresh_ring_with_same_history(&mut self) {
        let fresh = Arc::new(MotionRing::new(NonZeroUsize::new(8192).unwrap()));
        for sample in &self.fed_gyro {
            fresh.push(*sample);
        }
        self.ring = Arc::clone(&fresh);
        self.core.sync_gyro_ring(Some(fresh));
    }

    pub fn feed_all_frames(&mut self) {
        while self.next_frame < self.scenario.frames {
            self.feed_next_frame();
        }
    }

    /// Снимает итог (до снятия стабилизатора), снимает стабилизатор и читает файл журнала.
    pub fn finish(self) -> Outcome {
        let Self { core, probe, grids, .. } = self;
        let diagnostics = core.diagnostics();
        let final_memory = core.stabilizer.long_memory().to_words();
        let spec = core.stabilizer.config().spec();
        drop(core);
        Outcome {
            file: probe.finish(),
            diagnostics,
            grids,
            final_memory,
            spec,
        }
    }
}

/// Итог сценария.
pub(super) struct Outcome {
    pub file: JournalFile,
    pub diagnostics: StabilizerDiagnosticsSnapshot,
    pub grids: Vec<DeliveredFrame>,
    /// Долгая память стабилизатора после последнего кадра.
    pub final_memory: LongMemoryWords,
    /// Настройки, из которых построен стабилизатор.
    pub spec: StabilizerConfigSpec,
}

/// Отсчёты всех `gyro_samples` по порядку файла: `(время, x, y, z)`.
pub(super) fn journaled_gyro(file: &JournalFile) -> Vec<(i64, f32, f32, f32)> {
    let mut samples = Vec::new();
    for record in file.of_kind("gyro_samples") {
        let times = record["ts"].as_array().unwrap();
        assert_eq!(
            record["count"].as_u64().unwrap() as usize,
            times.len(),
            "count сходится с массивами"
        );
        assert!(times.len() <= 32, "пачка не больше 32 отсчётов");
        for (slot, time) in times.iter().enumerate() {
            let axis = |name: &str| record[name][slot].as_f64().unwrap() as f32;
            samples.push((time.as_i64().unwrap(), axis("x"), axis("y"), axis("z")));
        }
    }
    samples
}
