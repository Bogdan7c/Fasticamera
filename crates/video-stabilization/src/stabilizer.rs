//! Единый фасад видеостабилизатора [`VideoStabilizer`], объединяющий:
//! * потоковый 400 Гц интегратор гироскопа (`gyro_integrator`);
//! * слияние с `TYPE_GRAVITY` для `4K Horizon Leveling` и `1080p/720p 360° Horizon Lock` (`horizon`);
//! * адаптацию под оптостаб OIS (`ois`);
//! * `look-ahead` планировщик траектории в угловом пространстве `SO(3)` (`trajectory`);
//! * строгий ограничитель `ContainInSensorBounds` со страховочным авто-зумом `A2` (`bounds`);
//! * построитель 2D-сетки `WarpGrid` с построчным rolling shutter и `VA4` (`warp_grid`).

use camera_contract::geometry::{PixelRect, PixelSize};
use camera_contract::ids::LensFacing;
use camera_motion::{CameraGeometry, FrameTiming, GyroUnavailable, OpticalStabilization, StreamKey, TargetToReference};
use shell_contract::clock::BoottimeNanos;
use shell_contract::gravity::GravitySample;
use shell_contract::motion::{GyroSample, MotionRing};
use video_contract::{DynamicFramingCenter, HorizonBehavior, StabilizationMode, StabilizationSettings};

use crate::bounds::{
    AutoZoomState, SafeUvBounds, contain_in_sensor_bounds, full_360_lock_base_crop, max_inscribed_roll_angle_rad,
    max_no_upscale_crop_scale,
};
use crate::config::{
    AutoZoomPolicy, HorizonLevelingCropPolicy, OisCompensationMode, RadialDistortion, StabilizationConfigError,
    StabilizerConfig,
};
use crate::gyro_integrator::{GyroStreamIntegrator, device_quat_to_camera};
use crate::horizon::{HorizonTracker, compute_horizon_roll_decision, roll_correction_to_camera_quat};
use crate::ois::OisHybridModel;
use crate::rotation::UnitQuat;
use crate::trajectory::{LookAheadPlanner, PlannedFramePose};
use crate::warp_grid::{FrameRollingShutterLut, WarpBuildParams, WarpGrid, build_warp_grid};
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

/// Минимальный полезный угол выравнивания горизонта (`5°`), ниже которого режим `Leveling`
/// при политике `NoUpscale` не включается (например, на полном сенсоре `16:9` для `4K`).
const MIN_USEFUL_LEVELING_ROLL_DEG: f64 = 5.0;

/// Упакованный отложенный кадр внутри очереди `look-ahead`.
#[derive(Debug, Clone)]
struct BufferedFramePayload {
    input: FrameStabilizationInput,
    bounds_rect: PixelRect,
    base_crop_scale: f64,
    auto_zoom_cap: Option<f64>,
    horizon_behavior: HorizonBehavior,
    ois_mode: OisCompensationMode,
    user_zoom_center_uv: [f64; 2],
    framing: DynamicFramingCenter,
    gyro_step_available: Result<(), GyroUnavailable>,
    rs_lut: FrameRollingShutterLut,
    /// Оценка вертикали «вверх» в осях устройства на момент ЭТОГО кадра (без сдвига на look-ahead!).
    world_up_in_device: Option<crate::rotation::Vec3>,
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

/// Основной владелец состояния видеостабилизации.
#[derive(Debug, Clone)]
pub struct VideoStabilizer {
    config: StabilizerConfig,
    integrator: GyroStreamIntegrator,
    horizon: HorizonTracker,
    ois: OisHybridModel,
    planner: LookAheadPlanner<BufferedFramePayload>,
    auto_zoom: AutoZoomState,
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
            config,
            integrator: GyroStreamIntegrator::default(),
            horizon: HorizonTracker::new(),
            ois: OisHybridModel::new(),
            planner: LookAheadPlanner::new(),
            auto_zoom: AutoZoomState::new(),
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
    pub fn reset(&mut self) {
        self.integrator.clear();
        self.horizon.reset();
        self.ois.reset();
        self.planner.reset();
        self.auto_zoom.reset();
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
            self.update_timing_without_stab(&input, gravity);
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
            });
        }

        // При перевороте `задняя ↔ фронт` сбрасываем траекторию и авто-зум, т.к. направление обзора
        // и геометрия камеры изменились; при переходе `cam2 ↔ cam3` одного направления — сохраняем.
        if let Some(facing) = input.lens_facing {
            if self.last_facing.is_some_and(|prev| prev != facing) {
                self.ois.reset();
                self.auto_zoom.reset();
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

                let lut = FrameRollingShutterLut::build_for_ois(
                    &self.integrator,
                    &input.geometry,
                    &input.timing,
                    frame_ois_mode,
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
            self.resolve_horizon_crop_for_frame(raw_horizon_behavior, bounds_rect.size, input.output_extent);
        let user_zoom = resolve_user_zoom(input.valid_area, input.user_zoom_crop, input.output_extent);
        let base_crop_scale = base_crop_only * user_zoom.scale;
        let auto_zoom_cap = raw_auto_zoom_cap.map(|cap| cap * user_zoom.scale);
        let payload = BufferedFramePayload {
            input,
            bounds_rect,
            base_crop_scale,
            auto_zoom_cap,
            horizon_behavior,
            ois_mode: frame_ois_mode,
            user_zoom_center_uv: user_zoom.center_uv,
            framing: self.framing,
            gyro_step_available: coverage,
            rs_lut,
            world_up_in_device,
        };

        let target_depth = self.config.effective_look_ahead();
        let ready = self.planner.push_and_pop_ready(
            payload,
            center_ns.round() as i64,
            delta_dev,
            target_depth,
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
        let drained = self.planner.flush(self.config.settings());
        drained
            .into_iter()
            .map(|planned| self.finalize_planned_frame(planned))
            .collect()
    }

    fn resolve_horizon_crop_for_frame(
        &self,
        raw_horizon: HorizonBehavior,
        valid_size: PixelSize,
        output_extent: PixelSize,
    ) -> (HorizonBehavior, f64, Option<f64>) {
        match raw_horizon {
            HorizonBehavior::Full360Lock => (
                HorizonBehavior::Full360Lock,
                full_360_lock_base_crop(
                    valid_size,
                    output_extent,
                    self.config.base_crop_scale(),
                    self.config.safety_margin_px(),
                ),
                None,
            ),
            HorizonBehavior::Disabled => (HorizonBehavior::Disabled, self.config.base_crop_scale(), None),
            HorizonBehavior::Leveling => match self.config.horizon_leveling_crop_policy() {
                HorizonLevelingCropPolicy::FixedScale => {
                    (HorizonBehavior::Leveling, self.config.base_crop_scale(), None)
                }
                HorizonLevelingCropPolicy::NoUpscale => {
                    let max_no_upscale = max_no_upscale_crop_scale(valid_size, output_extent);
                    if max_no_upscale <= 1.0 + 1e-4 {
                        // Сенсор не даёт 1:1 запаса (полный сенсор 16:9 или меньше выхода): Horizon отключается.
                        return (HorizonBehavior::Disabled, 1.0, Some(1.0));
                    }
                    let capped_base = self.config.base_crop_scale().min(max_no_upscale).max(1.0);
                    let max_roll_deg = max_inscribed_roll_angle_rad(
                        valid_size,
                        output_extent,
                        capped_base,
                        self.config.safety_margin_px(),
                    )
                    .to_degrees();
                    if max_roll_deg < MIN_USEFUL_LEVELING_ROLL_DEG {
                        // Напр., 4096×2304 (16:9) для 4K (3840×2160): крен ~2°, режим горизонта отключается.
                        return (HorizonBehavior::Disabled, capped_base, Some(max_no_upscale));
                    }
                    (HorizonBehavior::Leveling, capped_base, Some(max_no_upscale))
                }
            },
        }
    }

    fn effective_horizon_behavior(&self) -> HorizonBehavior {
        match self.config.settings().mode {
            StabilizationMode::Horizon => self.config.horizon_behavior(),
            StabilizationMode::Off | StabilizationMode::Standard | StabilizationMode::Action => {
                HorizonBehavior::Disabled
            }
        }
    }

    fn update_timing_without_stab(&mut self, input: &FrameStabilizationInput, gravity: Option<GravitySample>) {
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
        self.horizon.update(center_ns.round() as i64, delta_dev, gravity);
        self.last_frame_center_ns = Some(center_ns);
        self.last_stream = Some(input.stream.clone());
        if let Some(facing) = input.lens_facing {
            self.last_facing = Some(facing);
        }
    }

    fn finalize_planned_frame(&mut self, planned: PlannedFramePose<BufferedFramePayload>) -> StabilizerOutput {
        let payload = planned.payload;
        let input = &payload.input;
        let clock = input.geometry.clock_offset();
        let center_ns = input.timing.center_mid_exposure_nanos(clock).round() as i64;
        let _ = payload.ois_mode;

        if let Err(gyro_err) = payload.gyro_step_available {
            let safe_grid = WarpGrid::identity(
                self.config.grid(),
                input.valid_area,
                input.output_extent,
                self.config.distortion(),
            );
            return StabilizerOutput::Degraded {
                frame: StabilizedFrame {
                    frame_id: input.frame_id,
                    stream: input.stream.clone(),
                    warp_grid: safe_grid,
                    local_angular_speed_rad_s: 0.0,
                },
                reason: StabilizationDegradedReason::GyroUnavailable(gyro_err),
            };
        }

        // 1. Поправка стабилизации траектории в осях камеры: `Δq_cam = A · Δq_dev · Aᵀ`.
        // Если включено удержание горизонта (`Leveling` или `Full360Lock`), убираем Z-составляющую
        // траекторного фильтра: за крен целиком и точно без отставания отвечает `HorizonTracker`,
        // иначе при вращении на 360° фильтр `look-ahead` тянет крен в противоход.
        let q_stab_raw = device_quat_to_camera(planned.device_stabilization_delta, input.geometry.gyro_axes());
        let q_stab_cam = match payload.horizon_behavior {
            HorizonBehavior::Disabled => q_stab_raw,
            HorizonBehavior::Leveling | HorizonBehavior::Full360Lock => strip_camera_roll_z(q_stab_raw),
        };

        // 2. Поправка горизонта вокруг оптической оси `z` камеры.
        let max_leveling_roll = max_inscribed_roll_angle_rad(
            payload.bounds_rect.size,
            input.output_extent,
            payload.base_crop_scale,
            self.config.safety_margin_px(),
        );
        let roll_decision = compute_horizon_roll_decision(
            payload.horizon_behavior,
            payload.world_up_in_device,
            input.geometry.gyro_axes(),
            self.config.orientation_hint(),
            max_leveling_roll,
        );
        let q_roll_cam = roll_correction_to_camera_quat(roll_decision.correction_roll_rad);

        // Итоговая желаемая трансформация: сначала выровнять крен горизонта в виртуальном кадре,
        // затем довернуть по траекторному сглаживанию.
        let desired_correction = q_stab_cam.then(q_roll_cam);

        // 3. Строгий ограничитель границ (`ContainInSensorBounds` + страховочный авто-зум A2).
        let safe_bounds = SafeUvBounds::from_valid_and_active_rect(
            input.valid_area,
            payload.bounds_rect,
            self.config.safety_margin_px(),
        );
        let grid_dims = self.config.grid();
        let distortion = self.config.distortion();
        let base_crop = payload.base_crop_scale;
        let rs_lut = &payload.rs_lut;
        let applied_roll_deg = roll_decision.correction_roll_rad.to_degrees() as f32;

        let effective_auto_zoom = match (self.config.auto_zoom(), payload.auto_zoom_cap) {
            (AutoZoomPolicy::Disabled, _) => AutoZoomPolicy::Disabled,
            (
                AutoZoomPolicy::Enabled {
                    max_zoom,
                    release_tau_s,
                },
                Some(cap_total),
            ) => {
                let allowed_zoom = (cap_total / base_crop.max(1.0)).min(max_zoom);
                if allowed_zoom <= 1.0 + 1e-4 {
                    AutoZoomPolicy::Disabled
                } else {
                    AutoZoomPolicy::Enabled {
                        max_zoom: allowed_zoom,
                        release_tau_s,
                    }
                }
            }
            (policy, None) => policy,
        };

        let bounded = contain_in_sensor_bounds(
            desired_correction,
            payload.framing,
            center_ns,
            effective_auto_zoom,
            &mut self.auto_zoom,
            |candidate_corr, candidate_framing, auto_zoom| {
                let grid = build_warp_grid(
                    &WarpBuildParams {
                        grid: grid_dims,
                        valid_area: input.valid_area,
                        output_extent: input.output_extent,
                        geometry: &input.geometry,
                        distortion,
                        timing: &input.timing,
                        camera_correction: candidate_corr,
                        total_crop_scale: base_crop * auto_zoom,
                        framing: candidate_framing,
                        applied_roll_deg,
                        applied_auto_zoom: auto_zoom as f32,
                        boundary_clamped: false,
                        user_zoom_center_uv: payload.user_zoom_center_uv,
                    },
                    rs_lut,
                );
                grid.fits_within(safe_bounds)
            },
        );

        let candidate_grid = build_warp_grid(
            &WarpBuildParams {
                grid: grid_dims,
                valid_area: input.valid_area,
                output_extent: input.output_extent,
                geometry: &input.geometry,
                distortion,
                timing: &input.timing,
                camera_correction: bounded.camera_correction,
                total_crop_scale: base_crop * bounded.applied_auto_zoom,
                framing: bounded.framing,
                applied_roll_deg,
                applied_auto_zoom: bounded.applied_auto_zoom as f32,
                boundary_clamped: bounded.boundary_clamped || roll_decision.clamped,
                user_zoom_center_uv: payload.user_zoom_center_uv,
            },
            rs_lut,
        );
        // Если даже при нулевой поправке rolling shutter выводит край за [0..1]² из-за отсутствия запаса
        // сенсора (например, фронталка 2304×1728 под 4K с запретом авто-зума), отдаём тождественную сетку.
        let final_grid = if candidate_grid.all_vertices_within_unit_bounds() {
            candidate_grid
        } else {
            WarpGrid::identity(grid_dims, input.valid_area, input.output_extent, distortion)
        };

        StabilizerOutput::Ready(StabilizedFrame {
            frame_id: input.frame_id,
            stream: input.stream.clone(),
            warp_grid: final_grid,
            local_angular_speed_rad_s: planned.local_speed_rad_s,
        })
    }

    fn effective_bounds_rect(&self, valid_area: PixelRect) -> PixelRect {
        let Some(active) = self.active_source_rect else {
            return valid_area;
        };
        let v_right = valid_area.left.saturating_add(valid_area.size.width);
        let v_bottom = valid_area.top.saturating_add(valid_area.size.height);
        let a_right = active.left.saturating_add(active.size.width);
        let a_bottom = active.top.saturating_add(active.size.height);
        let left = active.left.max(valid_area.left);
        let top = active.top.max(valid_area.top);
        let right = a_right.min(v_right);
        let bottom = a_bottom.min(v_bottom);
        if right <= left || bottom <= top {
            return valid_area;
        }
        PixelRect {
            left,
            top,
            size: PixelSize::new(right - left, bottom - top),
        }
    }
}

/// Удаляет поворот вокруг оптической оси `z` камеры из кватерниона `q` (сохраняя pitch и yaw),
/// чтобы управление креном целиком принадлежало `HorizonTracker` без конфликта с фильтром траектории.
fn strip_camera_roll_z(q: UnitQuat) -> UnitQuat {
    let m = q.to_matrix();
    // Направление оптической оси Z после поворота задаёт pitch/yaw; крен по Z убираем выравниванием roll = 0.
    let forward = [m[0][2], m[1][2], m[2][2]];
    let z_len = (forward[0] * forward[0] + forward[1] * forward[1] + forward[2] * forward[2]).sqrt();
    if z_len < 1e-6 {
        return q;
    }
    let f = [forward[0] / z_len, forward[1] / z_len, forward[2] / z_len];
    // Кратчайший поворот, переводящий [0, 0, 1] в f (нулевой крен вокруг оси взгляда).
    let dot = f[2].clamp(-1.0, 1.0);
    if dot > 1.0 - 1e-10 {
        return UnitQuat::IDENTITY;
    }
    if dot < -1.0 + 1e-10 {
        return UnitQuat::from_axis_angle([0.0, 1.0, 0.0], std::f64::consts::PI);
    }
    let axis = [-f[1], f[0], 0.0];
    UnitQuat::from_axis_angle(axis, dot.acos())
}

/// Выбирает режим компенсации OIS строго по паспорту текущей камеры:
/// на ширике (`cam3`) и фронте (`cam1`), где OIS отсутствует, всегда используется `PureGyro`.
fn effective_ois_mode(configured: OisCompensationMode, geometry: &CameraGeometry) -> OisCompensationMode {
    match geometry.stabilization() {
        OpticalStabilization::Absent => OisCompensationMode::PureGyro,
        OpticalStabilization::ActiveUnreported => configured,
    }
}
