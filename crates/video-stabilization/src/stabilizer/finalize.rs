//! Сборка выдаваемого кадра: желаемая поправка (траектория + горизонт) → ограничитель границ сенсора →
//! сетка варпа и отчёт о горизонте.
//!
//! # Как складывается поправка кадра
//! Поправка камеры раскладывается на сдвиг и крен: `R_corr = swing · R_z(roll)` (луч выходного кадра
//! `d_out` берётся с сенсора как `d_sensor = R_corr · d_out`).
//! * **Сдвиг** (`pitch/yaw`) всегда даёт траекторный фильтр.
//! * **Крен** зависит от режима:
//!   * горизонт не удерживается — крен траекторного фильтра (сглаживание, как в `Action`);
//!   * горизонт удерживается и вертикаль известна — крен целиком задаёт вертикаль (у неё нет
//!     отставания; траекторный фильтр на обороте в `360°` тянул бы крен в противоход);
//!   * горизонт запрошен, но вертикали нет ([`HorizonReference::Unavailable`]) — крен траекторного
//!     фильтра: без опоры выравнивать нечем, но и бросать крен несглаженным нельзя.
//!
//!   Между вторым и третьим случаем крен переводится плавно весом [`HorizonEngagement`].

use camera_motion::GyroUnavailable;
use video_contract::{DynamicFramingCenter, HorizonBehavior};

use super::facts::{FactsInputs, GridSource, StabilizationFacts};
use super::{
    BufferedFramePayload, FrameStabilizationInput, StabilizationDegradedReason, StabilizedFrame, StabilizerOutput,
    VideoStabilizer,
};
use crate::bounds::{SafeUvBounds, max_inscribed_roll_angle_rad};
use crate::bounds_limiter::{BoundsLimiter, ContainRequest, CorrectionDemand};
use crate::config::{GridDimensions, RadialDistortion};
use crate::gyro_integrator::device_quat_to_camera;
use crate::horizon::{HorizonReference, HorizonRollDecision, compute_horizon_roll_decision};
use crate::horizon_report::{FrameHorizonReport, HorizonReportInputs};
use crate::orientation::UpDirection;
use crate::rotation::{UnitQuat, Vec3};
use crate::trajectory::{PlannedFramePose, SmoothingWindowFacts};
use crate::warp_grid::{WarpBuildParams, WarpGrid, build_warp_grid};

/// Желаемая поправка кадра вместе с решением по горизонту, из которого она получена.
struct DesiredCorrection {
    demand: CorrectionDemand,
    horizon: HorizonRollDecision,
    /// Часть желаемого крена, которая сглаживает дрожь траектории, а не выравнивает горизонт.
    smoothing_roll_rad: f64,
}

/// Служебные отметки, записываемые в готовую сетку варпа.
#[derive(Clone, Copy)]
struct GridMarks {
    /// Крен горизонта, вошедший в сетку, радианы (`0`, если горизонт не удерживается).
    horizon_roll_rad: f64,
    /// Отличается ли применённая поправка от желаемой из-за пределов.
    boundary_clamped: bool,
}

/// Что в итоге применено к кадру: сетка и всё, что нужно отчётам о ней.
struct AppliedFrame {
    grid: WarpGrid,
    roll_rad: f64,
    smoothing_roll_rad: f64,
    limited_by_range: bool,
    /// Применённая поправка камеры (`IDENTITY`, если поворот не применялся).
    correction: UnitQuat,
    auto_zoom: f64,
    /// Упор в границы сенсора (см. [`StabilizationFacts::clamped`]).
    clamped: bool,
    grid_source: GridSource,
}

/// Всё неизменное для кадра, из чего строится его сетка варпа при любой пробной поправке.
struct FrameGridSource<'a> {
    grid: GridDimensions,
    distortion: RadialDistortion,
    payload: &'a BufferedFramePayload,
}

impl FrameGridSource<'_> {
    /// Сетка варпа кадра для поправки `camera_correction`, центра `framing` и авто-зума `auto_zoom`.
    fn build(
        &self,
        camera_correction: UnitQuat,
        framing: DynamicFramingCenter,
        auto_zoom: f64,
        marks: GridMarks,
    ) -> WarpGrid {
        let input = &self.payload.input;
        build_warp_grid(
            &WarpBuildParams {
                grid: self.grid,
                valid_area: input.valid_area,
                output_extent: input.output_extent,
                geometry: &input.geometry,
                distortion: self.distortion,
                timing: &input.timing,
                camera_correction,
                total_crop_scale: self.payload.base_crop_scale * auto_zoom,
                framing,
                applied_roll_deg: marks.horizon_roll_rad.to_degrees() as f32,
                applied_auto_zoom: auto_zoom as f32,
                boundary_clamped: marks.boundary_clamped,
                user_zoom_center_uv: self.payload.user_zoom_center_uv,
            },
            &self.payload.rs_lut,
        )
    }

    /// Тождественная сетка кадра: запасной выход, когда у сенсора нет запаса ни под какую поправку.
    fn identity(&self) -> WarpGrid {
        let input = &self.payload.input;
        WarpGrid::identity(self.grid, input.valid_area, input.output_extent, self.distortion)
    }
}

impl VideoStabilizer {
    /// Превращает кадр, вышедший из очереди `look-ahead`, в готовый стабилизированный кадр.
    pub(super) fn finalize_planned_frame(
        &mut self,
        mut planned: PlannedFramePose<BufferedFramePayload>,
    ) -> StabilizerOutput {
        // Первый кадр сцены читает память выдачи уже обнулённой (раньше она нужна кадрам до сцены, см.
        // `reset_drift_memory`). Делается до любых ранних выходов: деградированный кадр тоже начинает сцену.
        if planned.payload.starts_scene {
            self.reset_issue_side_memory();
        }
        if planned.payload.world_up_in_device.is_none() {
            planned.payload.world_up_in_device = self.vertical_learned_after_push(&planned.payload.input);
        }
        let payload = &planned.payload;
        let input = &payload.input;
        let center_ns = input
            .timing
            .center_mid_exposure_nanos(input.geometry.clock_offset())
            .round() as i64;
        let reference = payload.horizon_reference();
        // «Верх» ролика берётся по времени ВЫДАВАЕМОГО кадра: заморозка на запись действует и на кадры,
        // уже стоявшие в очереди, поэтому в файле «верх» постоянен с первого кадра.
        let up_direction = self.orientation.up_direction_at(center_ns);
        let source = FrameGridSource {
            grid: self.config.grid(),
            distortion: self.config.distortion(),
            payload,
        };

        if let Err(gyro_unavailable) = &payload.gyro_step_available {
            return degraded_frame(
                &source,
                reference,
                *gyro_unavailable,
                &self.bounds_limiter,
                planned.window,
            );
        }

        let desired = self.desired_correction(&planned, up_direction, center_ns);
        let horizon_held = payload.horizon_behavior != HorizonBehavior::Disabled;

        let safe_bounds = SafeUvBounds::from_valid_and_active_rect(
            input.valid_area,
            payload.bounds_rect,
            self.config.safety_margin_px(),
        );
        let fit_marks = GridMarks {
            horizon_roll_rad: 0.0,
            boundary_clamped: false,
        };
        let bounded = self.bounds_limiter.contain(
            ContainRequest {
                demand: desired.demand,
                virtual_pose: planned.smoothed_device_pose,
                framing: payload.framing,
                frame_time_ns: center_ns,
                auto_zoom: self.auto_zoom_policy_for_frame(payload.base_crop_scale, payload.auto_zoom_cap),
            },
            &mut self.auto_zoom,
            |correction, framing, auto_zoom| {
                source
                    .build(correction, framing, auto_zoom, fit_marks)
                    .fits_within(safe_bounds)
            },
        );

        let limited_by_range = desired.horizon.clamped || bounded.roll_limited;
        let candidate_grid = source.build(
            bounded.camera_correction,
            bounded.framing,
            bounded.applied_auto_zoom,
            GridMarks {
                horizon_roll_rad: if horizon_held { bounded.applied_roll_rad } else { 0.0 },
                boundary_clamped: bounded.boundary_clamped || desired.horizon.clamped,
            },
        );
        // Если даже при нулевой поправке rolling shutter выводит край за [0..1]² из-за отсутствия запаса
        // сенсора (например, фронталка 2304×1728 под 4K с запретом авто-зума), отдаём тождественную сетку.
        // Тогда к кадру не применено никакого крена, поворота и автозума — отчёт и факты обязаны сказать
        // именно это, а упором такой кадр считается: запаса у сенсора не нашлось.
        let candidate_fits = candidate_grid.all_vertices_within_unit_bounds();
        let applied = if candidate_fits {
            AppliedFrame {
                grid: candidate_grid,
                roll_rad: bounded.applied_roll_rad,
                smoothing_roll_rad: desired.smoothing_roll_rad,
                limited_by_range,
                correction: bounded.camera_correction,
                auto_zoom: bounded.applied_auto_zoom,
                clamped: bounded.boundary_clamped,
                grid_source: GridSource::Solved,
            }
        } else {
            AppliedFrame {
                grid: source.identity(),
                roll_rad: 0.0,
                smoothing_roll_rad: 0.0,
                limited_by_range: true,
                correction: UnitQuat::IDENTITY,
                auto_zoom: 1.0,
                clamped: true,
                grid_source: GridSource::FallbackIdentity,
            }
        };

        let camera_roll_rad =
            (horizon_held && reference == HorizonReference::Gravity).then_some(desired.horizon.measured_roll_rad);
        let facts = StabilizationFacts::from_applied(FactsInputs {
            grid: &applied.grid,
            processing_rect: payload.bounds_rect,
            correction: applied.correction,
            auto_zoom: applied.auto_zoom,
            clamped: applied.clamped,
            grid_source: applied.grid_source,
            limiter: &self.bounds_limiter,
            look_ahead: planned.window,
        });
        StabilizerOutput::Ready(StabilizedFrame {
            frame_id: input.frame_id,
            stream: input.stream.clone(),
            warp_grid: applied.grid,
            local_angular_speed_rad_s: planned.local_speed_rad_s,
            horizon: FrameHorizonReport::new(HorizonReportInputs {
                behavior: payload.horizon_behavior,
                reference,
                camera_roll_rad,
                applied_roll_rad: applied.roll_rad,
                smoothing_roll_rad: applied.smoothing_roll_rad,
                limited_by_range: applied.limited_by_range,
            }),
            facts,
        })
    }

    /// Вертикаль для кадра, который был подан раньше первого показания гравитации.
    ///
    /// Датчик гравитации запускается вместе со стабилизатором, и первые один-три кадра приходят без его
    /// показаний. Но кадр выдаётся позже, чем подан (очередь `look-ahead`), и к моменту выдачи вертикаль
    /// обычно уже известна. Тогда она переносится назад во времени точным поворотом гироскопа:
    /// `u_dev(сейчас) = ΔRᵀ · u_dev(кадр)`, откуда `u_dev(кадр) = ΔR · u_dev(сейчас)`, где
    /// `ΔR = R_dev(кадр)⁻¹ · R_dev(сейчас)`. Так горизонт ровный с первого выданного кадра, без рывка
    /// и без плавного «доворота» в начале ролика.
    fn vertical_learned_after_push(&self, input: &FrameStabilizationInput) -> Option<Vec3> {
        let up_now = self.horizon.world_up_in_device()?;
        let now_ns = self.last_frame_center_ns?;
        let frame_ns = input.timing.center_mid_exposure_nanos(input.geometry.clock_offset());
        self.integrator
            .check_coverage(frame_ns, now_ns, self.config.max_gyro_gap())
            .ok()?;
        let rotation_since_frame = self.integrator.device_rotation_between(frame_ns, now_ns);
        Some(rotation_since_frame.rotate_vec(up_now))
    }

    /// Желаемая поправка кадра: сдвиг от траекторного фильтра, крен — от фильтра или от вертикали
    /// (см. описание модуля).
    fn desired_correction(
        &mut self,
        planned: &PlannedFramePose<BufferedFramePayload>,
        up_direction: UpDirection,
        center_ns: i64,
    ) -> DesiredCorrection {
        let payload = &planned.payload;
        let input = &payload.input;
        let axes = input.geometry.gyro_axes();

        // Поправка траектории в осях камеры: `Δq_cam = A · Δq_dev · Aᵀ`, разложенная на сдвиг и крен.
        let trajectory =
            CorrectionDemand::from_correction(device_quat_to_camera(planned.device_stabilization_delta, axes));

        let max_leveling_roll_rad = max_inscribed_roll_angle_rad(
            payload.bounds_rect.size,
            input.output_extent,
            payload.base_crop_scale,
            self.config.safety_margin_px(),
        );
        let horizon = compute_horizon_roll_decision(
            payload.horizon_behavior,
            payload.world_up_in_device,
            axes,
            up_direction,
            max_leveling_roll_rad,
        );

        // Кадр без удержания горизонта для плавного включения равносилен кадру без вертикали: если
        // горизонт включат посреди потока, крен перейдёт к вертикали плавно, а не скачком.
        let engagement_reference = match payload.horizon_behavior {
            HorizonBehavior::Disabled => HorizonReference::Unavailable,
            HorizonBehavior::Leveling | HorizonBehavior::Full360Lock => payload.horizon_reference(),
        };
        let horizon_weight = self.horizon_engagement.weight_at(center_ns, engagement_reference);
        let roll_rad = wrap_to_half_turn(
            trajectory.roll_rad + horizon_weight * wrap_to_half_turn(horizon.correction_roll_rad - trajectory.roll_rad),
        );

        DesiredCorrection {
            demand: CorrectionDemand {
                swing: trajectory.swing,
                roll_rad,
            },
            horizon,
            smoothing_roll_rad: (1.0 - horizon_weight) * trajectory.roll_rad,
        }
    }
}

/// Кадр при дыре в гироскопе: движение не подделывается, выдаётся безопасная тождественная сетка и
/// честная причина; крен к кадру не применён.
fn degraded_frame(
    source: &FrameGridSource<'_>,
    reference: HorizonReference,
    gyro_unavailable: GyroUnavailable,
    limiter: &BoundsLimiter,
    look_ahead: SmoothingWindowFacts,
) -> StabilizerOutput {
    let input = &source.payload.input;
    let warp_grid = source.identity();
    // Применено ровно «ничего»: нулевая поправка, автозум `1`. Упором кадр не считается — ограничитель к нему
    // не обращался; его накопленные смещения в фактах — просто состояние, которое осталось как было.
    let facts = StabilizationFacts::from_applied(FactsInputs {
        grid: &warp_grid,
        processing_rect: source.payload.bounds_rect,
        correction: UnitQuat::IDENTITY,
        auto_zoom: 1.0,
        clamped: false,
        grid_source: GridSource::Unsolved,
        limiter,
        look_ahead,
    });
    StabilizerOutput::Degraded {
        frame: StabilizedFrame {
            frame_id: input.frame_id,
            stream: input.stream.clone(),
            warp_grid,
            local_angular_speed_rad_s: 0.0,
            horizon: FrameHorizonReport::without_roll(source.payload.horizon_behavior, reference),
            facts,
        },
        reason: StabilizationDegradedReason::GyroUnavailable(gyro_unavailable),
    }
}

/// Приводит угол к диапазону `(−π, π]`: смешивание кренов идёт по кратчайшей дуге.
fn wrap_to_half_turn(angle_rad: f64) -> f64 {
    let full_turn = 2.0 * std::f64::consts::PI;
    let wrapped = angle_rad.rem_euclid(full_turn);
    if wrapped > std::f64::consts::PI {
        wrapped - full_turn
    } else {
        wrapped
    }
}
