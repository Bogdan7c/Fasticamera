//! Живой контроллер видеостабилизации внутри `render-loop` (`сессия video 07`).
//!
//! Управляет:
//! * ленивыми подписками на 400 Гц гироскоп и вектор гравитации (поднимаются только при активной
//!   стабилизации и полностью отключаются при `Detach`/`Off`);
//! * бесшовной очередью [`LookAheadQueue`] на `RawFrameLease` без единой копии кадра на CPU;
//! * переводом выходных [`WarpGrid`] в GPU-буферы [`VideoWarpGrid`] и публикацией активного
//!   снимка в [`ActiveWarpGridSlot`] для точной обратной проекции тап-фокуса;
//! * нулевой утечкой лизингов при сбросе (хвост записи D1 дописывают естественные кадры; `flush` не подключён: кадры
//!   окна, которые сброс выбрасывает, НЕ довыдаются, а называются в журнале `frame_discarded`, решение владельца sim-04d).

use std::sync::Arc;
use std::time::Duration;

use ash::vk;
use camera_contract::frame_passport::{FrameCaptureMeta, FrameSequence, RawFramePassport, StreamPassport};
use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::ids::{CameraId, LensFacing};
use camera_contract::lens_echo::LensResultEcho;
use camera_contract::lens_shading::ValidAreaOnSensor;
use camera_motion::{CameraGeometry, DeviceMotionProfile, FrameTiming, StreamEpoch, StreamKey, TargetToReference};
use frame_journal::record::{StabConfigReason, StabControlOp, StabIngest, StabilizationCause};
use isp_vulkan::video::VideoWarpGrid;
use raw_frame_stream::RawFrameLease;
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::{GravityReading, GravitySample, GravitySubscription};
use shell_contract::motion::{GyroSubscription, MotionRing, MotionSource};
use video_contract::{HorizonBehavior, StabilizationMode, StabilizationSettings};
use video_stabilization::{
    FrameStabilizationInput, FramingPolicy, ProcessingFieldRequest, StabilizerConfig, StabilizerConfigSpec,
    StabilizerOutput, VideoOrientationHint, VideoStabilizer, WarpGrid,
};

use self::geometry_source::AssumedGeometryWatch;
// Тесты модуля берут `OisCompensationMode` через `use super::*`.
use self::ingest_stream::IngestStreamTracker;
use self::journal_hooks::PushedFrame;
use self::journal_tape::{FrameKey, OutputFacts, OutputOutcome, StabilizerJournalTape, degraded_cause_of};
use self::plan_restart::PlanRestartTracker;
use self::sensor_start::{MotionSourceStart, gyro_request, start_gravity, start_gyro, warn_if_start_state_changed};
use self::timing_memory::StreamTimingMemory;
use super::journal::stabilization::{SharedGyroCursor, StabilizerInstance};
use super::look_ahead::{LookAheadQueue, QueuedFrameKey, ReleasableLease};
use super::pipelines::video_chain::VideoChainSpec;
use crate::viewfinder::stabilizer_health::{SensorStartState, StabilizerHealthDiagnostics};
use crate::viewfinder::{ActiveWarpGridSlot, ActiveWarpSnapshot, VideoHorizonFacts, VideoStabilizationAttachConfig};
#[cfg(test)]
use video_stabilization::OisCompensationMode;

mod discards;
mod geometry_source;
mod ingest_gates;
mod ingest_stream;
mod journal_hooks;
mod journal_tape;
mod orientation_control;
mod plan_restart;
mod scene_start;
mod sensor_start;
mod timing_memory;

pub(in crate::vulkan_backend::camera) use self::ingest_stream::IngestEpoch;
pub(in crate::vulkan_backend::camera) use self::journal_tape::GyroSamplesJournaling;
pub(in crate::vulkan_backend::camera) use self::orientation_control::LiveOrientationOutcome;

/// Запас окон кадров сверх глубины look-ahead: кадры шагов в полёте и очередь (раньше жёсткие 16 при глубине до 8).
const CROP_HISTORY_MARGIN_FRAMES: usize = crate::viewfinder::VIDEO_STEP_SLOTS + 5;
const GYRO_LOOKBACK_MARGIN_NS: i64 = 120_000_000;
const GYRO_LOOKAHEAD_MARGIN_NS: i64 = 40_000_000;

/// Минимальный паспорт кадра для стабилизатора (позволяет тестировать логику без живого `RawFrameLease`).
#[derive(Debug, Clone)]
pub(in crate::vulkan_backend::camera) struct StabilizerFrameMeta {
    pub camera: CameraId,
    /// Паспорт потока кадра: по нему стабилизатор опознаёт смену потока НА ПРИЁМЕ (тот же `Arc` — тот же поток), а не
    /// по номеру поколения выдачи сессии (тот растёт на выдаче, на глубину окна позже; см. `ingest_stream`).
    pub stream: Arc<StreamPassport>,
    pub valid_area: PixelRect,
    pub sensor_area: ValidAreaOnSensor,
    pub sensor_orientation: camera_contract::geometry::SensorOrientation,
    pub lens_facing: LensFacing,
    pub sensor_timestamp: camera_contract::capture_result::SensorTimestamp,
    /// Номер кадра в потоке камеры: вместе с меткой сенсора это ключ кадра в журнале.
    pub sequence: FrameSequence,
    /// Что объектив сообщил в ответе камеры (режим OIS, фокусное расстояние): только для журнала.
    pub lens_echo: LensResultEcho,
    pub exposure: Option<Duration>,
    pub readout_skew: Option<Duration>,
    /// Номинальный перекос затвора потока, если приложение его знает (запасное значение для кадров без
    /// метаданных, пока в потоке не было ни одного кадра с настоящим перекосом). Источника в паспорте потока
    /// пока нет, поэтому [`Self::from_passport`] оставляет `None`.
    pub nominal_readout: Option<Duration>,
    pub screen_crop_rect: PixelRect,
    pub target_extent: vk::Extent2D,
    /// Прочитанная область плана кадра (план по зуму выбран при приёме): граница окна стабилизатора. `None` — план
    /// не построен, окно ограничено всей областью.
    pub plan_source_crop: Option<PixelRect>,
}

impl StabilizerFrameMeta {
    /// Собирает описание кадра из паспорта живого [`RawFrameLease`]. Сторону камеры `lens_facing` определяет вызывающий
    /// (каталог объективов сессии): паспорт её не несёт, а угадывание по идентификатору камеры на другом телефоне
    /// ошибётся.
    pub(in crate::vulkan_backend::camera) fn from_passport(
        passport: &RawFramePassport,
        lens_facing: LensFacing,
        screen_crop_rect: PixelRect,
        target_extent: vk::Extent2D,
        plan_source_crop: Option<PixelRect>,
    ) -> Self {
        let (exposure, readout_skew, lens_echo) = match &passport.capture {
            FrameCaptureMeta::Paired(details) => (
                details.result.exposure_time,
                details.result.rolling_shutter_skew,
                details.result.three_a.lens_echo,
            ),
            FrameCaptureMeta::Missing { .. } => (None, None, LensResultEcho::UNREPORTED),
        };
        Self {
            camera: passport.stream.camera.clone(),
            stream: Arc::clone(&passport.stream),
            valid_area: passport.stream.valid_area,
            sensor_area: passport.stream.sensor_area,
            sensor_orientation: passport.stream.sensor_orientation,
            lens_facing,
            sensor_timestamp: passport.sensor_timestamp,
            sequence: passport.sequence,
            lens_echo,
            exposure,
            readout_skew,
            nominal_readout: None,
            screen_crop_rect,
            target_extent,
            plan_source_crop,
        }
    }
}

/// Результат подачи нового кадра в [`StabilizerCore`].
pub(in crate::vulkan_backend::camera) enum StabilizeIngest<L> {
    /// Кадр удержан внутри `LookAheadQueue` без копирования; экран/кодер ждут заполнения окна.
    Buffering,
    /// Окно готово: к отображению/кодированию выдаётся парный лизинг + готовая GPU-сетка варпа и факты о
    /// горизонте кадра (`horizon` — `None`, когда стабилизатор кадр не обработал: нет геометрии или тайминга).
    Ready {
        lease: L,
        warp_grid: Option<VideoWarpGrid>,
        horizon: Option<VideoHorizonFacts>,
    },
}

/// Сводка диагностики стабилизатора для [`crate::viewfinder::VideoProbeSinkDiagnostics`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) struct StabilizerDiagnosticsSnapshot {
    pub active: bool,
    pub buffered_frames: u32,
    pub degraded_frames: u64,
    /// Запуск датчиков и счётчики урезанных кадров.
    pub health: StabilizerHealthDiagnostics,
    /// «Верх» ролика: ориентация, к которой стабилизатор идёт или уже пришёл.
    pub orientation: VideoOrientationHint,
    /// Ориентация заморожена на время записи.
    pub orientation_frozen: bool,
    /// Начатые плавные переезды «верха».
    pub live_orientation_transitions: u64,
    /// Запросы поворота, пришедшие во время записи и отложенные.
    pub live_orientation_deferred_while_recording: u64,
}

/// Ошибка инициализации живого стабилизатора.
#[derive(Debug, Clone, thiserror::Error)]
pub(in crate::vulkan_backend::camera) enum StabilizerInitError {
    #[error("неверная конфигурация стабилизатора: {0}")]
    InvalidConfig(String),
}

/// Обобщённое ядро очереди look-ahead и траекторного стабилизатора (используется с [`RawFrameLease`] в проде
/// и с тестовым отслеживанием лизингов в модульных тестах).
pub(in crate::vulkan_backend::camera) struct StabilizerCore<L: ReleasableLease> {
    stabilizer: VideoStabilizer,
    queue: LookAheadQueue<L>,
    gyro: Option<GyroSubscription>,
    shared_gyro_ring: Option<Arc<MotionRing>>,
    motion_source: Option<Arc<dyn MotionSource>>,
    gravity: Option<GravitySubscription>,
    motion_profile: Option<Arc<DeviceMotionProfile>>,
    active_warp_slot: ActiveWarpGridSlot,
    last_gyro_ns: Option<i64>,
    next_frame_id: u64,
    degraded_frames: u64,
    /// Журнальная половина экземпляра (по умолчанию выключена): события основы о кадрах без стабилизации и все
    /// записи слоя «Stabilization & Gyro». Состояние стабилизатора рождается здесь, поэтому и записи отдаём отсюда.
    tape: StabilizerJournalTape,
    /// Тест-шов: принудительный отказ раннего выхода (кадр без геометрии / с негодным временем): в продукте оба
    /// недостижимы, а журнал обязан их видеть.
    #[cfg(test)]
    injected_rejection: Option<journal_tape_tests::InjectedRejection>,
    health: StabilizerHealthDiagnostics,
    timing_memory: StreamTimingMemory,
    /// Опознание потока на приёме кадра: эпоха ключа потока стабилизатора, памяти времени и записи `stab_input`.
    ingest_stream: IngestStreamTracker,
    /// Направление камеры последнего поданного кадра: по нему ядро знает, что стабилизатор начнёт план заново.
    plan_restart: PlanRestartTracker,
    /// Какие камеры уже получили предупреждение о придуманной геометрии (одно на камеру).
    assumed_geometry_watch: AssumedGeometryWatch,
    frame_crops: std::collections::VecDeque<(u64, PixelRect, PixelSize)>,
    /// Сколько окон кадров помнить: глубина look-ahead этого взвода + запас на кадры в полёте.
    crop_history_capacity: usize,
    /// Отложенный поворот телефона и счётчики живой ориентации (см. `orientation_control`).
    orientation_book: orientation_control::OrientationBook,
}

/// Спецификация конфигурации стабилизатора из настроек присоединения. Единственное место сборки: из этой же
/// спецификации проверяется и поле обработки цепочки (`ProcessingFieldRequest`), поэтому окно стабилизатора и поле,
/// которое цепочка обрабатывает, не могут разойтись (тест `processing_field_matches_the_runtime_stabilizer_crops`).
pub(in crate::vulkan_backend::camera) fn stabilizer_config_spec_of(
    config: &VideoStabilizationAttachConfig,
    look_ahead_frames: usize,
    framing: FramingPolicy,
) -> StabilizerConfigSpec {
    StabilizerConfigSpec {
        settings: StabilizationSettings {
            mode: config.mode,
            sensitivity: config.sensitivity,
            pan_response: config.pan_response,
        },
        horizon_behavior: config.horizon_behavior,
        look_ahead_frames,
        latency_budgets: config.latency_budgets,
        ois_mode: config.ois_mode,
        horizon_leveling_crop_policy: config.horizon_crop_policy,
        orientation_hint: config.orientation_hint,
        framing,
        ..StabilizerConfigSpec::default()
    }
}

/// Запрос поля обработки цепочки для настроек присоединения стабилизатора: режим, поведение горизонта и политика
/// кропа выравнивания — всё, от чего зависит размер окна. Остальные настройки (чувствительность, отклик панорамы,
/// OIS, ориентация) окна не меняют; это закреплено тестом `processing_field_matches_the_runtime_stabilizer_crops`.
pub(in crate::vulkan_backend::camera) fn field_request_for(
    config: &VideoStabilizationAttachConfig,
    framing: FramingPolicy,
) -> ProcessingFieldRequest {
    ProcessingFieldRequest {
        mode: config.mode,
        horizon_behavior: config.horizon_behavior,
        leveling_crop_policy: config.horizon_crop_policy,
        framing,
    }
}

/// Боевой контроллер стабилизатора видеопотока в [`super::video_probe::VideoProbeController`].
pub(in crate::vulkan_backend::camera) type VideoStabilizerRuntime = StabilizerCore<RawFrameLease>;

impl<L: ReleasableLease> StabilizerCore<L> {
    /// Создаёт контроллер стабилизации, лениво поднимая подписки на гироскоп и гравитацию
    /// или разделяя живое кольцо `existing_gyro_ring`, уже открытое шумодавом.
    pub(in crate::vulkan_backend::camera) fn new(
        config: VideoStabilizationAttachConfig,
        chain_spec: VideoChainSpec,
        motion_source: Option<Arc<dyn MotionSource>>,
        existing_gyro_ring: Option<Arc<MotionRing>>,
        motion_profile: Option<Arc<DeviceMotionProfile>>,
        active_warp_slot: ActiveWarpGridSlot,
    ) -> Result<Self, StabilizerInitError> {
        let look_ahead = if config.mode == StabilizationMode::Off {
            0
        } else {
            // Потолок глубины — общий для стабилизатора и пула кадров (`MAX_LOOK_AHEAD_FRAMES`).
            config
                .look_ahead_frames
                .clamp(1, video_stabilization::MAX_LOOK_AHEAD_FRAMES)
        };
        let spec = stabilizer_config_spec_of(&config, look_ahead, chain_spec.field_request.framing);
        let validated =
            StabilizerConfig::new(spec).map_err(|err| StabilizerInitError::InvalidConfig(err.to_string()))?;
        log_effective_look_ahead(&validated);

        // Датчики открываются ТОЛЬКО при активной стабилизации (решение VD9: при Off = 0 Вт расхода).
        // Если MotionBridge уже держит `ClaimedSensor::Gyro`, берём его кольцо напрямую без дублирования.
        // Отказ запуска не глотается: он записывается в `health` и журнал (стабилизация идёт без датчика).
        let mut health = StabilizerHealthDiagnostics::default();
        let (gyro, shared_gyro_ring, gravity) = if config.mode != StabilizationMode::Off {
            let (gyro, shared_ring) = if let Some(ring) = existing_gyro_ring {
                health.note_gyro_start(SensorStartState::SharedWithDenoise);
                (None, Some(ring))
            } else {
                (Self::start_own_gyro(motion_source.as_deref(), &mut health), None)
            };
            let gravity = if config.horizon_behavior != HorizonBehavior::Disabled {
                Self::start_own_gravity(motion_source.as_deref(), &mut health)
            } else {
                None
            };
            (gyro, shared_ring, gravity)
        } else {
            (None, None, None)
        };

        active_warp_slot.clear();
        // Окна кадров помнятся на глубину look-ahead и кадры шагов в полёте, а не на фиксированные 16.
        let crop_history_capacity = look_ahead.saturating_add(CROP_HISTORY_MARGIN_FRAMES);
        Ok(Self {
            stabilizer: VideoStabilizer::new(validated),
            queue: LookAheadQueue::new(look_ahead.saturating_add(2).max(2)),
            crop_history_capacity,
            gyro,
            shared_gyro_ring,
            motion_source,
            gravity,
            motion_profile,
            active_warp_slot,
            last_gyro_ns: None,
            next_frame_id: 1,
            degraded_frames: 0,
            tape: StabilizerJournalTape::default(),
            #[cfg(test)]
            injected_rejection: None,
            health,
            timing_memory: StreamTimingMemory::default(),
            ingest_stream: IngestStreamTracker::default(),
            plan_restart: PlanRestartTracker::default(),
            assumed_geometry_watch: AssumedGeometryWatch::default(),
            frame_crops: std::collections::VecDeque::with_capacity(crop_history_capacity),
            orientation_book: orientation_control::OrientationBook::default(),
        })
    }

    /// Подключает приёмник журнала «чёрного ящика» под номером экземпляра `instance` и сразу пишет `stab_config`
    /// (`created`): настройки, из которых построен этот стабилизатор.
    #[must_use]
    pub(in crate::vulkan_backend::camera) fn with_journal(
        mut self,
        sink: frame_journal::JournalSink,
        instance: StabilizerInstance,
        gyro_cursor: SharedGyroCursor,
    ) -> Self {
        let mode = journal_tape::mode_label(self.stabilizer.config().settings().mode);
        self.tape = StabilizerJournalTape::attached(sink, instance, gyro_cursor, mode, self.crop_history_capacity);
        self.tape
            .note_config(StabConfigReason::Created, self.stabilizer.config());
        self
    }

    /// Кадр прошёл без стабилизации (нет геометрии камеры или тайминга, либо стабилизатор сам деградировал): счётчик
    /// и событие `stabilization_degraded` рождаются в одном месте. `key` — ключ кадра, о котором речь (у выходного
    /// кадра — ключ ВЫХОДНОГО).
    fn note_degraded_frame(&mut self, cause: StabilizationCause, key: Option<FrameKey>) {
        self.degraded_frames = self.degraded_frames.saturating_add(1);
        self.tape.note_degraded_frame(cause, key);
    }

    /// Возвращает собственное кольцо гироскопа стабилизатора, чтобы `MotionBridge` мог читать его без
    /// повторного захвата `ClaimedSensor::Gyro`.
    pub(in crate::vulkan_backend::camera) fn own_gyro_ring(&self) -> Option<Arc<MotionRing>> {
        self.gyro.as_ref().map(|sub| Arc::clone(sub.ring()))
    }

    /// Синхронизирует источник гироскопа с живым кольцом шумодава: подхватывает его или
    /// занимает `ClaimedSensor::Gyro` самостоятельно, если шумодав отключился на лету.
    pub(in crate::vulkan_backend::camera) fn sync_gyro_ring(&mut self, live_denoise_ring: Option<Arc<MotionRing>>) {
        if self.gyro.is_some() || self.stabilizer.config().settings().mode == StabilizationMode::Off {
            return;
        }
        if let Some(ring) = live_denoise_ring {
            let ring_changed = self.is_other_ring_than_shared(&ring);
            self.shared_gyro_ring = Some(ring);
            self.health.note_gyro_start(SensorStartState::SharedWithDenoise);
            if ring_changed {
                self.note_ring_swapped();
            }
            return;
        }
        let had_shared_ring = self.shared_gyro_ring.take().is_some();
        self.gyro = Self::start_own_gyro(self.motion_source.as_deref(), &mut self.health);
        if had_shared_ring || self.gyro.is_some() {
            self.note_ring_swapped();
        }
    }

    /// Открывает собственную подписку гироскопа; исход (в том числе отказ) записывается в `health`.
    fn start_own_gyro(
        source: Option<&dyn MotionSource>,
        health: &mut StabilizerHealthDiagnostics,
    ) -> Option<GyroSubscription> {
        let previous = health.gyro_start();
        let outcome = start_gyro(source, gyro_request());
        let state = outcome.state();
        health.note_gyro_start(state);
        match outcome {
            MotionSourceStart::Started(subscription) => Some(subscription),
            MotionSourceStart::Unavailable { detail, .. } => {
                warn_if_start_state_changed("gyro", previous, state, &detail);
                None
            }
        }
    }

    /// Открывает подписку гравитации; исход записывается в `health`.
    fn start_own_gravity(
        source: Option<&dyn MotionSource>,
        health: &mut StabilizerHealthDiagnostics,
    ) -> Option<GravitySubscription> {
        let previous = health.gravity_start();
        let outcome = start_gravity(source);
        let state = outcome.state();
        health.note_gravity_start(state);
        match outcome {
            MotionSourceStart::Started(subscription) => Some(subscription),
            MotionSourceStart::Unavailable { detail, .. } => {
                warn_if_start_state_changed("gravity", previous, state, &detail);
                None
            }
        }
    }

    /// Передаёт в стабилизатор свежие показания гироскопа вручную (для детерминированных ПК-тестов).
    #[cfg(test)]
    pub(in crate::vulkan_backend::camera) fn ingest_gyro_samples_for_test(
        &mut self,
        samples: &[shell_contract::motion::GyroSample],
    ) {
        self.stabilizer.ingest_gyro_samples(samples);
    }

    /// Подаёт очередной кадр в стабилизатор; возвращает либо `Buffering`, либо готовый кадр с его сеткой варпа.
    pub(in crate::vulkan_backend::camera) fn ingest_frame(
        &mut self,
        lease: L,
        meta: &StabilizerFrameMeta,
        image_alignment: Option<TargetToReference>,
    ) -> StabilizeIngest<L> {
        let frame_id = self.next_frame_id;
        self.next_frame_id = self.next_frame_id.saturating_add(1);
        // Один вопрос к журналу на кадр: дальше весь кадр работает по этому снимку (слой выключен — ноль работы).
        self.tape.begin_frame();
        let key = FrameKey::of(meta);
        // Поток опознаётся здесь, на приёме: одна эпоха на ключ потока стабилизатора, память времени и запись журнала.
        let epoch = self.ingest_stream.observe(&meta.stream);

        let Some(resolved_geometry) = self.geometry_for(meta) else {
            self.note_rejected_input(StabIngest::NoGeometry, frame_id, meta, epoch, None, None);
            self.note_degraded_frame(StabilizationCause::NoGeometry, Some(key));
            return StabilizeIngest::Ready {
                lease,
                warp_grid: None,
                horizon: None,
            };
        };
        // Придуманная геометрия считается в здоровье и называется в логе (раз на камеру); сам расчёт не меняется.
        self.note_geometry_source(meta, &resolved_geometry);
        let geometry = resolved_geometry.geometry;
        // Недостающие выдержку/перекос берём из памяти ТОГО ЖЕ потока, а не подставляем 8 мс и ноль.
        let resolved_timing = self.timing_memory.resolve(meta, epoch);
        if resolved_timing.used_fallback {
            self.health.note_frame_with_fallback_metadata();
        }
        let Some(timing) = self.timing_for(meta, resolved_timing) else {
            self.note_rejected_input(
                StabIngest::BadTiming,
                frame_id,
                meta,
                epoch,
                Some(&resolved_geometry),
                Some(resolved_timing),
            );
            self.note_degraded_frame(StabilizationCause::BadTiming, Some(key));
            return StabilizeIngest::Ready {
                lease,
                warp_grid: None,
                horizon: None,
            };
        };

        self.pull_gyro_into_stabilizer(&timing, &geometry);
        let gravity_sample = read_latest_gravity(self.gravity.as_ref());
        if self.needs_vertical_reference() && gravity_sample.is_none() {
            self.health.note_frame_without_vertical_reference();
        }
        let output_extent = PixelSize::new(meta.target_extent.width.max(2), meta.target_extent.height.max(2));
        // Окну разрешено двигаться только по тому полю, которое цепочка РЕАЛЬНО обработала: границу берём из плана
        // сетки той же функцией, что рисует кадр (`VideoChainSpec::plan_for`), второй копии формул нет. Иначе
        // края окна читали бы необработанные данные (чёрные или «растянутые» края файла).
        // План по зуму кадра выбран при приёме (`FramePlanBook`) и приходит в `meta`: широкий или чёткий, но тот же,
        // с которым кадр потом обработает шумодав.
        self.stabilizer.set_active_source_rect(meta.plan_source_crop);

        let input = FrameStabilizationInput {
            frame_id,
            stream: StreamKey {
                camera: meta.camera.clone(),
                epoch: StreamEpoch(epoch.0),
            },
            geometry,
            valid_area: meta.valid_area,
            output_extent,
            timing,
            image_alignment,
            user_zoom_crop: Some(meta.screen_crop_rect),
            lens_facing: Some(meta.lens_facing),
        };

        // Смена направления камеры: стабилизатор начнёт план заново, кадры окна уже не выйдут — отпускаем и называем их.
        self.release_frames_before_plan_restart(meta.lens_facing);
        let evicted = self.queue.push(frame_id, lease);
        self.report_evicted_frames(&evicted);
        self.push_crop_meta(frame_id, meta.screen_crop_rect, meta.sensor_area.active_array);
        self.tape.remember_frame(frame_id, key);

        let out = self.stabilizer.push_frame(input, gravity_sample);
        // Запись входа — после возврата `push_frame`: в ней отчёт стабилизатора о подаче и память ПОСЛЕ вызова.
        let pushed = PushedFrame {
            frame_id,
            meta,
            epoch,
            geometry: &resolved_geometry,
            timing: &timing,
            output_extent,
            gravity: gravity_sample,
        };
        self.note_pushed_input(&pushed);
        self.map_output_to_ingest(out)
    }

    /// Режим стабилизации опирается на вертикаль (горизонт включён), поэтому кадру нужна гравитация.
    fn needs_vertical_reference(&self) -> bool {
        self.stabilizer.config().settings().mode != StabilizationMode::Off
            && self.stabilizer.config().horizon_behavior() != HorizonBehavior::Disabled
    }

    /// Немедленно отпускает все удержанные лизинги при обрыве потока или аварийном завершении сессии. Отдаёт ключи
    /// отпущенных кадров: они никогда не станут выходами цепочки, и называет их вызывающий (он знает причину:
    /// поток ушёл или путь закрыт).
    pub(in crate::vulkan_backend::camera) fn abort_and_release(&mut self) -> Vec<QueuedFrameKey> {
        self.tape.note_control(StabControlOp::Reset, None, self.next_frame_id);
        self.tape.forget_frames();
        // Поток ушёл: следующий кадр начнёт новую эпоху приёма (номер не обнуляется: ключ не повторится).
        self.ingest_stream.forget_stream();
        self.plan_restart.forget();
        self.stabilizer.reset();
        self.frame_crops.clear();
        self.active_warp_slot.clear();
        self.queue.clear_and_release()
    }

    /// Метка сенсора (нс) кадра, который стабилизатор выдаст на выход следующим: он уже лежит в окне look-ahead, хотя
    /// из очереди видоискателя давно взят. `None` — окно пусто (стабилизация выключена или кадров ещё нет).
    pub(in crate::vulkan_backend::camera) fn next_output_sensor_timestamp_ns(&self) -> Option<i64> {
        self.queue.next_output_sensor_timestamp_ns()
    }

    /// Снимок текущей диагностики стабилизатора.
    pub(in crate::vulkan_backend::camera) fn diagnostics(&self) -> StabilizerDiagnosticsSnapshot {
        StabilizerDiagnosticsSnapshot {
            active: self.stabilizer.config().settings().mode != StabilizationMode::Off,
            buffered_frames: u32::try_from(self.queue.len()).unwrap_or(u32::MAX),
            degraded_frames: self.degraded_frames,
            health: self.health,
            orientation: self.stabilizer.orientation(),
            orientation_frozen: self.stabilizer.is_orientation_frozen(),
            live_orientation_transitions: self.orientation_book.transitions(),
            live_orientation_deferred_while_recording: self.orientation_book.deferred_requests(),
        }
    }

    fn pull_gyro_into_stabilizer(&mut self, timing: &FrameTiming, geometry: &CameraGeometry) {
        let Some(ring) = self
            .gyro
            .as_ref()
            .map(GyroSubscription::ring)
            .or(self.shared_gyro_ring.as_ref())
        else {
            return;
        };
        let clock = geometry.clock_offset();
        let start_ns = timing
            .exposure_start()
            .as_nanos()
            .saturating_add(clock.as_nanos())
            .saturating_sub(GYRO_LOOKBACK_MARGIN_NS);
        let end_ns = timing
            .row_mid_exposure_nanos(f64::from(timing.rows().saturating_sub(1)), clock)
            .round() as i64;
        let query_to = end_ns.saturating_add(GYRO_LOOKAHEAD_MARGIN_NS);
        let query_from = self.last_gyro_ns.map_or(start_ns, |prev| prev.min(start_ns));
        if query_to >= query_from {
            // ОДНО чтение кольца на кадр: те же отсчёты идут и стабилизатору, и в журнал (иначе они увидели бы
            // разное, а «высокая вода» стала бы неверной). Это ровно то, что делает `VideoStabilizer::ingest_gyro_ring`.
            let delivered = ring.samples_between(
                BoottimeNanos::from_nanos(query_from),
                BoottimeNanos::from_nanos(query_to),
            );
            self.stabilizer.ingest_gyro_samples(&delivered);
            self.tape.note_gyro_delivered(&delivered);
            self.last_gyro_ns = Some(query_to);
        }
    }

    fn push_crop_meta(&mut self, frame_id: u64, crop: PixelRect, sensor_area: PixelSize) {
        if self.frame_crops.len() >= self.crop_history_capacity {
            let _ = self.frame_crops.pop_front();
        }
        self.frame_crops.push_back((frame_id, crop, sensor_area));
    }

    fn take_crop_meta(&mut self, frame_id: u64) -> Option<(PixelRect, PixelSize)> {
        let pos = self.frame_crops.iter().position(|(id, _, _)| *id == frame_id)?;
        for _ in 0..pos {
            let _ = self.frame_crops.pop_front();
        }
        self.frame_crops.pop_front().map(|(_, crop, area)| (crop, area))
    }

    fn map_output_to_ingest(&mut self, output: StabilizerOutput) -> StabilizeIngest<L> {
        let (sf, outcome) = match output {
            StabilizerOutput::Buffering { .. } => return StabilizeIngest::Buffering,
            StabilizerOutput::Ready(sf) => (sf, OutputOutcome::Ready),
            StabilizerOutput::Passthrough(sf) => (sf, OutputOutcome::Passthrough),
            StabilizerOutput::Degraded { frame, reason } => (frame, OutputOutcome::Degraded(reason)),
        };
        // Ключ ВЫХОДНОГО кадра (он отстаёт от входного на глубину look-ahead).
        let output_key = self.tape.recall_frame(sf.frame_id);
        if let OutputOutcome::Degraded(reason) = &outcome {
            self.note_degraded_frame(degraded_cause_of(reason), output_key);
        }
        let Some(popped) = self.queue.pop_by_id(sf.frame_id) else {
            return StabilizeIngest::Buffering;
        };
        self.report_orphaned_frames(&popped.orphaned);
        let lease = popped.lease;
        // Два разных признака одного кадра: сетка упёрлась в границу кадра (пока смещение границы не вернулось) и
        // выравнивание горизонта упёрлось в предел угла. Один кадр может нести оба.
        if sf.warp_grid.is_boundary_clamped() {
            self.health.note_frame_at_bounds_limit();
        }
        if sf.horizon.is_leveling_at_limit() {
            self.health.note_frame_at_horizon_limit();
        }
        let horizon = Some(VideoHorizonFacts::from_report(&sf.horizon));
        let warp_grid = convert_warp_grid(&sf.warp_grid).ok();
        // Запись выходного кадра рядом со счётчиками предела (E21): число кадров с признаком упора в журнале равно
        // росту `frames_at_bounds_limit`.
        if let Some(key) = output_key {
            self.tape.note_output(|| OutputFacts {
                key,
                outcome: &outcome,
                frame: &sf,
                shader_grid: warp_grid.as_ref(),
            });
        }
        if let Some((crop_rect, active_array_size)) = self.take_crop_meta(sf.frame_id) {
            self.active_warp_slot.set(ActiveWarpSnapshot {
                grid: Arc::new(sf.warp_grid),
                crop_rect,
                active_array_size,
            });
        }
        StabilizeIngest::Ready {
            lease,
            warp_grid,
            horizon,
        }
    }
}

/// Пишет в журнал действующую очередь `look-ahead` при старте стабилизатора: бюджет задержки режима и
/// глубину в кадрах. Бюджеты приходят параметрами запуска, и по этой строке на телефоне отличают
/// «разницы не видно» от «параметр не дошёл до фильтра».
fn log_effective_look_ahead(config: &StabilizerConfig) {
    let look_ahead = config.look_ahead_window();
    tracing::info!(
        target: "fasticamera::render::vulkan",
        mode = ?config.settings().mode,
        latency_budget_ms = look_ahead.time_budget.as_secs_f64() * 1e3,
        look_ahead_frames = look_ahead.max_frames,
        "видеостабилизация запущена: бюджет задержки look-ahead и глубина очереди"
    );
}

fn read_latest_gravity(sub: Option<&GravitySubscription>) -> Option<GravitySample> {
    let sub = sub?;
    match sub.slot().read() {
        GravityReading::Latest { sample, .. } => Some(sample),
        GravityReading::NoSampleYet => None,
    }
}

/// Переводит нейтральный [`WarpGrid`] из `video-stabilization` в GPU-буфер [`VideoWarpGrid`].
pub(in crate::vulkan_backend::camera) fn convert_warp_grid(grid: &WarpGrid) -> Result<VideoWarpGrid, String> {
    let cols = u32::try_from(grid.cols()).map_err(|_| "переполнение cols сетки варпа".to_owned())?;
    let rows = u32::try_from(grid.rows()).map_err(|_| "переполнение rows сетки варпа".to_owned())?;
    // «Неподвижная камера» едет вместе с сеткой: по ней сводка шейдера мерит сдвиг выборки (запись `video_warp`).
    // Картинку она не меняет — только наблюдение.
    let still = grid.still_reference();
    VideoWarpGrid::new(cols, rows, grid.sensor_uv().to_vec())
        .map(|converted| {
            converted.with_still_reference(isp_vulkan::video::WarpStillReference {
                scale: still.scale,
                offset: still.offset,
            })
        })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod discard_tests;
#[cfg(test)]
mod health_tests;
#[cfg(test)]
mod journal_tape_tests;
#[cfg(test)]
mod tests;
