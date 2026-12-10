//! Единый фасад видеостабилизатора [`VideoStabilizer`], объединяющий:
//! * потоковый 400 Гц интегратор гироскопа (`gyro_integrator`);
//! * слияние с `TYPE_GRAVITY` для `4K Horizon Leveling` и `1080p/720p 360° Horizon Lock` (`horizon`);
//! * адаптацию под оптостаб OIS (`ois`);
//! * `look-ahead` планировщик траектории в угловом пространстве `SO(3)` (`trajectory`);
//! * живую ориентацию ролика с плавным переездом «верха» и заморозкой на запись (`orientation`);
//! * ограничитель границ сенсора с памятью и страховочным авто-зумом `A2` (`bounds_limiter`, `bounds`);
//! * построитель 2D-сетки `WarpGrid` с построчным rolling shutter и `VA4` (`warp_grid`).
//!
//! Файл держит владельца состояния и приём кадров; сборка выдаваемого кадра — в `finalize`,
//! покадровые правила кропа и горизонта — в `frame_policy`.

mod finalize;
pub(crate) mod frame_policy;

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::ids::LensFacing;
use camera_motion::{CameraGeometry, FrameTiming, GyroUnavailable, StreamKey, TargetToReference};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravitySample;
use shell_contract::motion::{GyroSample, MotionRing};
use video_contract::{DynamicFramingCenter, HorizonBehavior, StabilizationMode, StabilizationSettings};

use self::frame_policy::effective_ois_mode;
use crate::bounds::AutoZoomState;
use crate::bounds_limiter::BoundsLimiter;
use crate::config::{
    OisCompensationMode, RadialDistortion, StabilizationConfigError, StabilizerConfig, VideoOrientationHint,
};
use crate::gyro_integrator::{GyroStreamIntegrator, device_quat_to_camera};
use crate::horizon::{HorizonEngagement, HorizonReference, HorizonTracker};
use crate::horizon_report::FrameHorizonReport;
use crate::ois::OisHybridModel;
use crate::orientation::{LiveOrientation, OrientationUpdate};
use crate::rotation::{UnitQuat, Vec3};
use crate::trajectory::LookAheadPlanner;
use crate::warp_grid::{FrameRollingShutterLut, RollingShutterLensModel, WarpGrid};
use crate::zoom_crop::resolve_user_zoom;

/// Входное описание одного видеокадра для стабилизатора.
#[derive(Debug, Clone)]
pub struct FrameStabilizationInput {
    /// Сквозной идентификатор кадра (возвращается вместе с готовым [`StabilizedFrame`]).
    pub frame_id: u64,
    /// Поток камеры и поколение (смена камеры меняет `StreamKey`, но не рвёт корпусную траекторию).
    pub stream: StreamKey,
    /// Геометрия камеры в пикселях буфера потока (вкл. сдвиг часов `+3 мс`).
    pub geometry: CameraGeometry,
    /// Полезная область сырого буфера камеры.
    pub valid_area: PixelRect,
    /// Целевой размер выходного видеокадра (`3840×2160`, `1920×1080`, `1280×720`).
    pub output_extent: PixelSize,
    /// Временные границы экспозиции и перекоса затвора кадра.
    pub timing: FrameTiming,
    /// Опциональное визуальное совмещение кадра от `camera-motion` / `motion-vulkan`
    /// (улучшает гибридную оценку при `OIS = ON`).
    pub image_alignment: Option<TargetToReference>,
    /// Прямоугольник пользовательского цифрового зума в координатах буфера (`None` — без доп. зума).
    pub user_zoom_crop: Option<PixelRect>,
    /// Направление камеры (`Back` / `Front`): переворот сбрасывает траекторию и отключает горизонт на фронте.
    pub lens_facing: Option<LensFacing>,
}

/// Упакованный отложенный кадр внутри очереди `look-ahead`.
#[derive(Debug, Clone)]
struct BufferedFramePayload {
    input: FrameStabilizationInput,
    bounds_rect: PixelRect,
    base_crop_scale: f64,
    auto_zoom_cap: Option<f64>,
    horizon_behavior: HorizonBehavior,
    user_zoom_center_uv: [f64; 2],
    framing: DynamicFramingCenter,
    gyro_step_available: Result<(), GyroUnavailable>,
    rs_lut: FrameRollingShutterLut,
    /// Оценка вертикали «вверх» в осях устройства на момент ЭТОГО кадра (без сдвига на look-ahead!).
    world_up_in_device: Option<Vec3>,
}

impl BufferedFramePayload {
    /// Есть ли у кадра опора для удержания горизонта.
    fn horizon_reference(&self) -> HorizonReference {
        horizon_reference_of(self.world_up_in_device)
    }
}

/// Опора горизонта по оценке вертикали: трекер отдаёт `None`, пока не принял ни одного показания гравитации.
fn horizon_reference_of(world_up_in_device: Option<Vec3>) -> HorizonReference {
    match world_up_in_device {
        Some(_) => HorizonReference::Gravity,
        None => HorizonReference::Unavailable,
    }
}

/// Причина честной деградации стабилизатора для одного кадра (без скрытого обмана «движения нет»).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StabilizationDegradedReason {
    /// Гироскоп не покрыл окно кадра или отсутствуют показания.
    GyroUnavailable(GyroUnavailable),
}

/// Готовый стабилизированный кадр на выходе из [`VideoStabilizer`].
#[derive(Debug, Clone, PartialEq)]
pub struct StabilizedFrame {
    /// Идентификатор входного кадра (строгий порядок FIFO).
    pub frame_id: u64,
    /// Поток, которому принадлежит кадр.
    pub stream: StreamKey,
    /// Готовая 2D-сетка варпа для шейдера `VideoFastIsp`.
    pub warp_grid: WarpGrid,
    /// Сглаженная угловая скорость вокруг этого кадра, рад/с.
    pub local_angular_speed_rad_s: f64,
    /// Отчёт о горизонте и применённом крене: угол встречного поворота превью («окно в мир»),
    /// признак «выравнивание на пределе» и наличие опоры-вертикали.
    pub horizon: FrameHorizonReport,
}

/// Различимый результат подачи кадра в [`VideoStabilizer::push_frame`].
#[derive(Debug, Clone, PartialEq)]
pub enum StabilizerOutput {
    /// Очередь `look-ahead` ещё накапливается (`0..look_ahead_frames` первых кадров).
    Buffering {
        /// Сколько кадров сейчас ждёт будущего окна.
        pending_frames: usize,
        /// Полная глубина буфера для текущего режима.
        target_depth: usize,
    },
    /// Кадр полностью стабилизирован (одноимённая задержка `look-ahead`).
    Ready(StabilizedFrame),
    /// Режим `Off`: мгновенная выдача вписанного кадра без `look-ahead` задержки и без варпа движений.
    Passthrough(StabilizedFrame),
    /// Деградация (например, дыра в гироскопе): выдан безопасный ограниченный кадр и явная причина.
    Degraded {
        /// Кадр с безопасной тождественной или частично выровненной сеткой (0 чёрных пикселей).
        frame: StabilizedFrame,
        /// Честная причина деградации.
        reason: StabilizationDegradedReason,
    },
}

impl StabilizerOutput {
    /// Выданный кадр, если он есть (в состоянии накопления `Buffering` кадра нет).
    #[must_use]
    pub const fn frame(&self) -> Option<&StabilizedFrame> {
        match self {
            Self::Buffering { .. } => None,
            Self::Ready(frame) | Self::Passthrough(frame) | Self::Degraded { frame, .. } => Some(frame),
        }
    }

    /// Отчёт о горизонте выданного кадра (см. [`FrameHorizonReport`]): на сколько превью должно повернуть
    /// кадр файла и упёрлось ли выравнивание в предел.
    #[must_use]
    pub fn horizon_report(&self) -> Option<FrameHorizonReport> {
        self.frame().map(|frame| frame.horizon)
    }
}

/// Основной владелец состояния видеостабилизации.
#[derive(Debug, Clone)]
pub struct VideoStabilizer {
    config: StabilizerConfig,
    integrator: GyroStreamIntegrator,
    horizon: HorizonTracker,
    horizon_engagement: HorizonEngagement,
    orientation: LiveOrientation,
    ois: OisHybridModel,
    planner: LookAheadPlanner<BufferedFramePayload>,
    auto_zoom: AutoZoomState,
    bounds_limiter: BoundsLimiter,
    framing: DynamicFramingCenter,
    active_source_rect: Option<PixelRect>,
    last_frame_center_ns: Option<f64>,
    last_stream: Option<StreamKey>,
    last_facing: Option<LensFacing>,
}

impl VideoStabilizer {
    /// Создаёт новый стабилизатор с проверенной конфигурацией.
    pub fn new(config: StabilizerConfig) -> Self {
        Self {
            // Старый путь: ориентация задана при создании и больше не меняется, пока её не обновят вживую.
            orientation: LiveOrientation::new(config.orientation_hint()),
            config,
            integrator: GyroStreamIntegrator::default(),
            horizon: HorizonTracker::new(),
            horizon_engagement: HorizonEngagement::default(),
            ois: OisHybridModel::new(),
            planner: LookAheadPlanner::new(),
            auto_zoom: AutoZoomState::new(),
            bounds_limiter: BoundsLimiter::new(),
            framing: DynamicFramingCenter::default(),
            active_source_rect: None,
            last_frame_center_ns: None,
            last_stream: None,
            last_facing: None,
        }
    }

    /// Текущая конфигурация стабилизатора.
    pub const fn config(&self) -> &StabilizerConfig {
        &self.config
    }

    /// Обновляет пользовательские настройки (режим, чувствительность, кривую панорамы).
    pub fn update_settings(&mut self, settings: StabilizationSettings) {
        let was_off = self.config.settings().mode == StabilizationMode::Off;
        let is_off = settings.mode == StabilizationMode::Off;
        self.config = self.config.with_settings(settings);
        if was_off != is_off && is_off {
            // При выключении стаба сбрасываем накопленный авто-зум.
            self.auto_zoom.reset();
        }
    }

    /// Обновляет политику горизонта (`Disabled / Leveling / Full360Lock`).
    pub fn update_horizon_behavior(&mut self, behavior: HorizonBehavior) {
        self.config = self.config.with_horizon_behavior(behavior);
    }

    /// Сообщает новую ориентацию телефона **без пересборки стабилизатора**: траектория, очередь
    /// `look-ahead`, оценка вертикали и авто-зум сохраняются, а «верх» ролика плавно переезжает к новой
    /// ориентации за [`crate::UP_TRANSITION_DURATION`] (меняется только цель выравнивания горизонта).
    ///
    /// Во время записи ориентация заморожена, запрос возвращает
    /// [`OrientationUpdate::IgnoredWhileFrozen`] и ничего не меняет.
    pub fn set_live_orientation(&mut self, orientation: VideoOrientationHint) -> OrientationUpdate {
        let update = self.orientation.set_live(orientation);
        self.config = self.config.with_orientation_hint(self.orientation.target());
        update
    }

    /// Замораживает ориентацию в момент нажатия «Запись». `file_orientation` — та ориентация, которая
    /// уходит в метатег поворота контейнера: весь файл пишется с этим «верхом». Незавершённый плавный
    /// переезд обрывается сразу (см. [`LiveOrientation::freeze_for_recording`]).
    pub fn freeze_orientation_for_recording(&mut self, file_orientation: VideoOrientationHint) {
        self.orientation.freeze_for_recording(file_orientation);
        self.config = self.config.with_orientation_hint(file_orientation);
    }

    /// Снимает заморозку ориентации после остановки записи.
    pub fn release_orientation_after_recording(&mut self) {
        self.orientation.release_after_recording();
    }

    /// Ориентация, к которой сейчас идёт или уже пришёл «верх» ролика.
    pub const fn orientation(&self) -> VideoOrientationHint {
        self.orientation.target()
    }

    /// Заморожена ли ориентация на время записи.
    pub const fn is_orientation_frozen(&self) -> bool {
        self.orientation.is_frozen()
    }

    /// Обновляет режим учёта оптостаба (`PureGyro / HybridWithOis`).
    pub fn update_ois_mode(&mut self, ois_mode: OisCompensationMode) {
        if self.config.ois_mode() != ois_mode {
            self.ois.reset();
        }
        self.config = self.config.with_ois_mode(ois_mode);
    }

    /// Обновляет модель дисторсии (например, при переключении `wide ↔ ultrawide`).
    pub fn update_distortion(&mut self, distortion: RadialDistortion) -> Result<(), StabilizationConfigError> {
        let mut spec = self.config.spec();
        spec.distortion = distortion;
        self.config = StabilizerConfig::new(spec)?;
        Ok(())
    }

    /// Обновляет задел `VA4` — внешний виртуальный центр кропа (`Center Stage`).
    pub fn update_framing_center(&mut self, framing: DynamicFramingCenter) {
        self.framing = framing;
    }

    /// Ограничивает допустимую область выборки `WarpGrid` фактическим очищенным прямоугольником
    /// `CleanedCellImage` (например, `4096×2736` в `4K` вместо полного `4096×3072`).
    pub fn set_active_source_rect(&mut self, rect: Option<PixelRect>) {
        self.active_source_rect = rect;
    }

    /// Сколько кадров сейчас находится в очереди ожидания `look-ahead`.
    pub fn pending_look_ahead_count(&self) -> usize {
        self.planner.pending_len()
    }

    /// Полный сброс истории траектории и датчиков (при старте новой записи/сессии).
    /// Ориентация ролика и её заморозка на запись сохраняются: это настройка, а не история.
    pub fn reset(&mut self) {
        self.integrator.clear();
        self.horizon.reset();
        self.horizon_engagement.reset();
        self.orientation.reset_frame_clock();
        self.ois.reset();
        self.planner.reset();
        self.auto_zoom.reset();
        self.bounds_limiter.reset();
        self.last_frame_center_ns = None;
        self.last_stream = None;
        self.last_facing = None;
    }

    /// Передаёт в стабилизатор свежие показания из потокового кольца [`MotionRing`].
    pub fn ingest_gyro_ring(&mut self, ring: &MotionRing, from: BoottimeNanos, to: BoottimeNanos) {
        self.integrator.ingest_from_ring(ring, from, to);
    }

    /// Передаёт срез показаний гироскопа (удобно для `raw-series` и тестов).
    pub fn ingest_gyro_samples(&mut self, samples: &[GyroSample]) {
        self.integrator.ingest_samples(samples);
    }

    /// Подаёт очередной кадр и (если окно `look-ahead` заполнено) возвращает готовый стабилизированный кадр.
    pub fn push_frame(&mut self, input: FrameStabilizationInput, gravity: Option<GravitySample>) -> StabilizerOutput {
        // Если включился режим `Off` и в буфере нет старого хвоста — мгновенный `Passthrough` без задержки
        // (с учётом цифрового зума или масштабирования фронталки `2304×1728 → 4K`).
        if self.config.settings().mode == StabilizationMode::Off && self.planner.pending_len() == 0 {
            let world_up_in_device = self.update_timing_without_stab(&input, gravity);
            let grid = match input.user_zoom_crop {
                Some(crop_rect) => WarpGrid::from_crop_rect(
                    self.config.grid(),
                    input.valid_area,
                    crop_rect,
                    input.output_extent,
                    self.config.distortion(),
                ),
                None => WarpGrid::identity(
                    self.config.grid(),
                    input.valid_area,
                    input.output_extent,
                    self.config.distortion(),
                ),
            };
            return StabilizerOutput::Passthrough(StabilizedFrame {
                frame_id: input.frame_id,
                stream: input.stream,
                warp_grid: grid,
                local_angular_speed_rad_s: 0.0,
                horizon: FrameHorizonReport::without_roll(
                    HorizonBehavior::Disabled,
                    horizon_reference_of(world_up_in_device),
                ),
            });
        }

        // При перевороте `задняя ↔ фронт` сбрасываем траекторию и авто-зум, т.к. направление обзора
        // и геометрия камеры изменились; при переходе `cam2 ↔ cam3` одного направления — сохраняем.
        if let Some(facing) = input.lens_facing {
            if self.last_facing.is_some_and(|prev| prev != facing) {
                self.ois.reset();
                self.auto_zoom.reset();
                self.bounds_limiter.reset();
                self.horizon_engagement.reset();
                self.planner.reset();
                self.last_frame_center_ns = None;
            }
            self.last_facing = Some(facing);
        }

        // При смене потока/линзы сбрасываем оценку смещения линзы OIS, но НЕ сбрасываем
        // мировую ориентацию корпуса `planner`, чтобы переход `wide ↔ ultrawide` был бесшовным!
        if self.last_stream.as_ref() != Some(&input.stream) {
            self.ois.reset();
            self.last_stream = Some(input.stream.clone());
        }

        let frame_ois_mode = effective_ois_mode(self.config.ois_mode(), &input.geometry);

        let clock = input.geometry.clock_offset();
        let row_start = input.timing.row_mid_exposure_nanos(0.0, clock);
        let row_end = input
            .timing
            .row_mid_exposure_nanos(f64::from(input.timing.rows().saturating_sub(1)), clock);
        let center_ns = input.timing.center_mid_exposure_nanos(clock);
        let prev_center_ns = self.last_frame_center_ns.unwrap_or(center_ns);

        let interval_start = row_start.min(row_end).min(prev_center_ns);
        let interval_end = row_start.max(row_end).max(prev_center_ns);
        let coverage = self
            .integrator
            .check_coverage(interval_start, interval_end, self.config.max_gyro_gap());

        let (delta_dev, rs_lut, world_up_in_device) = match coverage {
            Ok(()) => {
                let raw_dev_step = self.integrator.device_rotation_between(prev_center_ns, center_ns);
                let raw_cam_step = device_quat_to_camera(raw_dev_step, input.geometry.gyro_axes());
                let effective_cam_step = self.ois.effective_camera_step(
                    frame_ois_mode,
                    center_ns.round() as i64,
                    raw_cam_step,
                    &input.geometry,
                    input.image_alignment.as_ref(),
                );
                let effective_dev_step =
                    crate::gyro_integrator::camera_quat_to_device(effective_cam_step, input.geometry.gyro_axes());

                // Горизонт всегда обновляется по ЧЕСТНОМУ повороту корпуса `raw_dev_step`,
                // потому что OIS крен не гасит и вектор гравитации привязан к корпусу!
                let up = self.horizon.update(center_ns.round() as i64, raw_dev_step, gravity);

                // Доля поворота корпуса, доходящая до картинки за время чтения кадра, берётся из
                // положения линзы, которое модель OIS только что обновила для этого кадра.
                let lens_model = match frame_ois_mode {
                    OisCompensationMode::PureGyro => RollingShutterLensModel::RigidLens,
                    OisCompensationMode::HybridWithOis => RollingShutterLensModel::Stabilized(self.ois.lens_state()),
                };
                let lut = FrameRollingShutterLut::build_for_lens(
                    &self.integrator,
                    &input.geometry,
                    &input.timing,
                    lens_model,
                );
                (effective_dev_step, lut, up)
            }
            Err(_) => {
                // При дыре в гироскопе не подделываем движение, обновляем лишь оценку гравитации.
                let up = self
                    .horizon
                    .update(center_ns.round() as i64, UnitQuat::IDENTITY, gravity);
                (
                    UnitQuat::IDENTITY,
                    FrameRollingShutterLut::identity(input.timing.rows()),
                    up,
                )
            }
        };

        self.last_frame_center_ns = Some(center_ns);

        let raw_horizon_behavior = if input.lens_facing == Some(LensFacing::Front) {
            HorizonBehavior::Disabled
        } else {
            self.effective_horizon_behavior()
        };
        let bounds_rect = self.effective_bounds_rect(input.valid_area);
        let (horizon_behavior, base_crop_only, raw_auto_zoom_cap) =
            // Окно считается от ПОЛЕЗНОЙ области камеры, а не от поля обработки: сужение поля (`active_source_rect`)
            // ограничивает лишь то, куда окно может сместиться, и не меняет размер самого окна.
            self.resolve_horizon_crop_for_frame(raw_horizon_behavior, input.valid_area.size, input.output_extent);
        let user_zoom = resolve_user_zoom(input.valid_area, input.user_zoom_crop, input.output_extent);
        let base_crop_scale = base_crop_only * user_zoom.scale;
        let auto_zoom_cap = raw_auto_zoom_cap.map(|cap| cap * user_zoom.scale);
        let payload = BufferedFramePayload {
            input,
            bounds_rect,
            base_crop_scale,
            auto_zoom_cap,
            horizon_behavior,
            user_zoom_center_uv: user_zoom.center_uv,
            framing: self.framing,
            gyro_step_available: coverage,
            rs_lut,
            world_up_in_device,
        };

        let look_ahead = self.config.look_ahead_window();
        let target_depth = look_ahead.max_frames;
        let ready = self.planner.push_and_pop_ready(
            payload,
            center_ns.round() as i64,
            delta_dev,
            look_ahead,
            self.config.settings(),
        );

        match ready {
            None => StabilizerOutput::Buffering {
                pending_frames: self.planner.pending_len(),
                target_depth,
            },
            Some(planned) => self.finalize_planned_frame(planned),
        }
    }

    /// Выталкивает весь оставшийся хвост очереди `look-ahead` (при `StopRecording` или смене режима).
    pub fn flush(&mut self) -> Vec<StabilizerOutput> {
        let drained = self
            .planner
            .flush(self.config.look_ahead_window(), self.config.settings());
        drained
            .into_iter()
            .map(|planned| self.finalize_planned_frame(planned))
            .collect()
    }

    /// Ведёт часы кадров и оценку вертикали в режиме `Off`; возвращает текущую оценку «вверх».
    fn update_timing_without_stab(
        &mut self,
        input: &FrameStabilizationInput,
        gravity: Option<GravitySample>,
    ) -> Option<Vec3> {
        let clock = input.geometry.clock_offset();
        let center_ns = input.timing.center_mid_exposure_nanos(clock);
        let prev_center_ns = self.last_frame_center_ns.unwrap_or(center_ns);
        let delta_dev = if self
            .integrator
            .check_coverage(
                prev_center_ns.min(center_ns),
                prev_center_ns.max(center_ns),
                self.config.max_gyro_gap(),
            )
            .is_ok()
        {
            self.integrator.device_rotation_between(prev_center_ns, center_ns)
        } else {
            UnitQuat::IDENTITY
        };
        let world_up_in_device = self.horizon.update(center_ns.round() as i64, delta_dev, gravity);
        self.last_frame_center_ns = Some(center_ns);
        self.last_stream = Some(input.stream.clone());
        if let Some(facing) = input.lens_facing {
            self.last_facing = Some(facing);
        }
        world_up_in_device
    }
}
