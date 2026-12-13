//! Доведение вторичной камеры в `Dual-Cam` до рабочего потока и освобождение ресурсов.

use std::time::Instant;

use camera_contract::capabilities::{CameraDescriptor, FocusCapability};
use camera_contract::control::{CaptureIntent, OpticalStabilizationControl};
use camera_contract::dual_cam::{DualCamCommandRequest, DualCamPhase};
use camera_contract::exposure_stamp::ExposureStamp;
use camera_contract::flash::FlashControl;
use camera_contract::geometry::PixelSize;
use camera_contract::ids::LensFacing;
use camera_contract::raw_format::RawFormat;
use camera_contract::stream::{ReadoutAspect, ResolvedStream, TargetFrameRate};
use camera_contract::three_a::{AeAfLock, ExposureCompensationSupport};

use super::super::journal::{PlanFacts, RequestLine, RequestSubmission, SubmissionContext, nominal_frame_duration_ns};
use super::super::{CameraEngine, LOG_TARGET, OpenDevice, RepeatingRequest};
use super::SecondarySession;
use crate::backend::{DeviceGeneration, SessionGeneration};
use crate::backend_secondary::{SecondaryCamera, SecondarySupport};
use crate::command::CommandOutcome;
use crate::request_controls::{ExposurePlan, FocusPlan, RequestControls};
use crate::streaming_pause::StreamingPause;

impl CameraEngine {
    /// Доступ к вторичной камере бэкенда; `None` — бэкенд не поддерживает `Dual-Cam`.
    fn secondary_backend(&mut self) -> Option<&mut dyn SecondaryCamera> {
        match self.backend.secondary() {
            SecondarySupport::Available(camera) => Some(camera),
            SecondarySupport::Unsupported => None,
        }
    }

    /// Установить желаемый режим `Dual-Cam` (команда `SetDualCam`).
    pub(in crate::engine) fn decide_set_dual_cam(&mut self, request: DualCamCommandRequest) -> CommandOutcome {
        if !self.dual_cam.set_desired(request) {
            return CommandOutcome::AlreadyInState;
        }
        CommandOutcome::Accepted
    }

    /// Применить изменение `Dual-Cam` после публикации ответа на команду.
    pub(in crate::engine) fn apply_set_dual_cam(&mut self, now: Instant) {
        if self.dual_cam.is_requested() {
            // Сразу гасим тёплые соседние камеры до открытия фронталки (66 + 33 + 33 > 100).
            self.close_standby_resources();
            self.reconcile(now);
        } else {
            self.close_secondary_resources();
            self.reconcile(now);
        }
    }

    /// Закрыть вторичную камеру и освободить ресурсы на бэкенде.
    pub(in crate::engine) fn close_secondary_resources(&mut self) {
        if self.dual_cam.holds_resources()
            && let Some(backend) = self.secondary_backend()
        {
            backend.close_secondary();
        }
        self.dual_cam.clear_resources();
    }

    /// Перевести вторичную камеру в `Failed`, закрыв только её ресурсы. Основная не затрагивается.
    pub(in crate::engine) fn fail_secondary(&mut self, reason: impl Into<String>) {
        let reason = reason.into();
        tracing::warn!(target: LOG_TARGET, %reason, "вторичная камера Dual-Cam отказала");
        if let Some(backend) = self.secondary_backend() {
            backend.close_secondary();
        }
        self.dual_cam.session = None;
        self.dual_cam.device = None;
        self.dual_cam.phase = DualCamPhase::Failed;
        self.dual_cam.failure_reason = Some(reason);
    }

    /// Довести состояние вторичной камеры до желаемого. Вызывается хвостом `reconcile` после основной.
    pub(in crate::engine) fn sync_dual_cam(&mut self, _now: Instant) {
        if self.reconcile_is_blocked() {
            return;
        }
        let DualCamCommandRequest::Active {
            preferred_front_size,
            max_fps,
        } = self.dual_cam.desired()
        else {
            self.close_secondary_resources();
            return;
        };

        // Если основная камера не запрошена (например, после `Close`), вторичной работать незачем.
        if self.desired.target.is_none()
            || self.desired.streaming.is_none()
            || self.streaming_pause == StreamingPause::Paused
        {
            self.close_secondary_resources();
            return;
        }

        // Тёплые камеры запрещены, пока активен Dual-Cam (бюджет ресурсов HAL = 100).
        self.close_standby_resources();

        if self.dual_cam.phase == DualCamPhase::Failed {
            return;
        }

        let Some(front_descriptor) = self
            .catalog
            .cameras()
            .iter()
            .find(|descriptor| descriptor.capabilities.facing == LensFacing::Front)
            .cloned()
        else {
            self.fail_secondary("фронтальная камера не найдена в каталоге");
            return;
        };

        // Защита от попытки открыть одну и ту же физическую камеру одновременно как primary и secondary.
        if self
            .device
            .as_ref()
            .is_some_and(|device| device.camera == front_descriptor.id)
            || self.desired_camera_id().as_ref() == Some(&front_descriptor.id)
        {
            self.close_secondary_resources();
            return;
        }

        // Частота фронталки — ровно та, что запрошена приложением из спецификации взвода (частота файла): зашитого
        // потолка нет. Недопустимая частота — явный отказ, а не молчаливая подмена другой.
        let Ok(frame_rate) = TargetFrameRate::new(max_fps) else {
            self.fail_secondary(format!("недопустимая частота фронтальной камеры: {max_fps} к/с"));
            return;
        };
        let Some(stream) = resolve_secondary_stream(&front_descriptor, preferred_front_size, frame_rate) else {
            self.fail_secondary("нет подходящего RAW-потока для фронтальной камеры");
            return;
        };

        if self.secondary_backend().is_none() {
            self.fail_secondary("бэкенд не поддерживает одновременную вторичную камеру");
            return;
        }

        // Если уже открыто другое устройство или поток сменился — переоткрываем вторичную.
        let wrong_device = self
            .dual_cam
            .device
            .as_ref()
            .is_some_and(|device| device.camera != front_descriptor.id);
        let wrong_stream = self
            .dual_cam
            .session
            .as_ref()
            .is_some_and(|session| session.live.configured.stream != stream);
        if wrong_device || wrong_stream {
            self.close_secondary_resources();
        }

        // Шаг 1: открыть устройство вторичной.
        if self.dual_cam.device.is_none() {
            self.counters.devices_opened += 1;
            let generation = DeviceGeneration(self.counters.devices_opened);
            let open_res = {
                let Some(backend) = self.secondary_backend() else {
                    return;
                };
                backend.open_secondary_device(&front_descriptor.id, generation)
            };
            match open_res {
                Ok(()) => {
                    self.dual_cam.device = Some(OpenDevice {
                        camera: front_descriptor.id.clone(),
                        generation,
                    });
                    self.dual_cam.last_camera = Some(front_descriptor.id.clone());
                    self.dual_cam.phase = DualCamPhase::Opening;
                    self.dual_cam.open_count += 1;
                }
                Err(failure) => {
                    self.fail_secondary(format!("open_secondary_device: {failure}"));
                    return;
                }
            }
        }

        // Шаг 2: сконфигурировать сессию вторичной.
        if self.dual_cam.session.is_none() {
            self.counters.sessions_configured += 1;
            let generation = SessionGeneration(self.counters.sessions_configured);
            let config_res = {
                let Some(backend) = self.secondary_backend() else {
                    return;
                };
                backend.configure_secondary_session(&stream, generation)
            };
            match config_res {
                Ok(configured) => {
                    self.dual_cam.session = Some(SecondarySession::new(generation, configured));
                    self.dual_cam.phase = DualCamPhase::Configured;
                }
                Err(failure) => {
                    self.fail_secondary(format!("configure_secondary_session: {failure}"));
                    return;
                }
            }
        }

        // Шаг 3: поставить повторяющийся запрос с автономным вендорским AE/AWB фронталки.
        let needs_request = self
            .dual_cam
            .session
            .as_ref()
            .is_some_and(|session| !session.has_repeating());
        if needs_request {
            let controls = build_secondary_controls(&front_descriptor);
            // Бэкенд без вторичной камеры запрос не получит — номер не тратим (FR40).
            if self.secondary_backend().is_none() {
                return;
            }
            let ticket = self.request_tickets.issue();
            let req_res = {
                let Some(backend) = self.secondary_backend() else {
                    return;
                };
                backend.set_secondary_repeating_request(CaptureIntent::Preview, &controls, ticket)
            };
            match req_res {
                Ok(()) => {
                    if let Some(session) = self.dual_cam.session.as_mut() {
                        session.set_repeating(CaptureIntent::Preview, controls, ticket);
                        // Запрос вторичной камеры в журнал: номер общий с основным, и записи о нём должны быть.
                        self.journal.ae_request_accepted(
                            RequestLine::Secondary,
                            RequestSubmission {
                                ticket,
                                request: RepeatingRequest {
                                    intent: CaptureIntent::Preview,
                                    controls,
                                    flicker: camera_contract::three_a::FlickerProtectionSetting::Off,
                                },
                                plan: PlanFacts::UNATTRIBUTED,
                                context: SubmissionContext {
                                    last_result: None,
                                    stream_generation: session.live.generation.0,
                                    frame_duration_ns: nominal_frame_duration_ns(&session.live),
                                },
                            },
                        );
                    }
                    self.dual_cam.phase = DualCamPhase::Streaming;
                }
                Err(failure) => {
                    self.fail_secondary(format!("set_secondary_repeating_request: {failure}"));
                }
            }
        }
    }
}

/// Подбирает рабочий поток фронтальной камеры (RAW10 `2304×1728` на `CPH2447`) на запрошенной частоте
/// `frame_rate`; какой диапазон AE ей достанется — решает бэкенд (точный `[fps, fps]` или явный откат со счётчиком).
fn resolve_secondary_stream(
    descriptor: &CameraDescriptor,
    preferred_front_size: Option<PixelSize>,
    frame_rate: TargetFrameRate,
) -> Option<ResolvedStream> {
    let raw_format = RawFormat::Raw10;
    let preferred_opt = preferred_front_size.and_then(|preferred| {
        descriptor
            .capabilities
            .raw_streams
            .iter()
            .find(|opt| opt.format == raw_format && opt.size == preferred)
            .copied()
    });
    let chosen_opt = preferred_opt.or_else(|| {
        descriptor
            .capabilities
            .raw_streams
            .iter()
            .filter(|opt| opt.format == raw_format)
            // Берём самый крупный 4:3 поток (или просто самый крупный RAW10).
            .max_by_key(|opt| {
                let is_4_3 = opt.size.width * 3 == opt.size.height * 4;
                (u8::from(is_4_3), u64::from(opt.size.width) * u64::from(opt.size.height))
            })
            .copied()
    })?;

    Some(ResolvedStream {
        camera: descriptor.id.clone(),
        raw_format,
        buffer_size: chosen_opt.size,
        readout: ReadoutAspect::FourByThree,
        frame_rate,
    })
}

/// Целевая поправка вендорской AE для вторичной камеры в Dual-Cam (`log2(0.075 / 0.18) ≈ -1.26 EV`):
/// стандартный вендорский AE целится в 18 % линейного серого, тогда как ISP Fasticamera
/// откалиброван под `scene_middle_gray = 0.075`, без чего фронталка пересвечивается на +1.26 ступени.
const SECONDARY_VENDOR_AE_TARGET_EV: f64 = -1.26;

/// Вычисляет число шагов аппаратной экспокоррекции вторичной камеры (`ACAMERA_CONTROL_AE_EXPOSURE_COMPENSATION`).
fn secondary_vendor_ae_compensation_steps(support: ExposureCompensationSupport) -> i32 {
    match support {
        ExposureCompensationSupport::Supported {
            min_steps,
            max_steps,
            step_ev,
        } => {
            let Some(step) = step_ev.to_f64() else {
                return 0;
            };
            if !step.is_finite() || step <= 0.0 {
                return 0;
            }
            (SECONDARY_VENDOR_AE_TARGET_EV / step)
                .round()
                .clamp(f64::from(min_steps), f64::from(max_steps)) as i32
        }
        ExposureCompensationSupport::NotSupported => 0,
    }
}

/// Управляющие параметры повторяющегося запроса фронталки: автономный вендорский AE
/// (с выровненной целью `-1.26 EV` под наш ISP), непрерывный AF (или `FixedLens`) и выключенная вспышка.
fn build_secondary_controls(descriptor: &CameraDescriptor) -> RequestControls {
    let focus = match descriptor.capabilities.focus {
        FocusCapability::Fixed => FocusPlan::FixedLens,
        FocusCapability::Adjustable { .. } => FocusPlan::Continuous { region: None },
    };
    let compensation_steps =
        secondary_vendor_ae_compensation_steps(descriptor.capabilities.three_a.exposure_compensation);
    RequestControls {
        exposure: ExposurePlan::VendorAuto {
            compensation_steps,
            lock: AeAfLock::Unlocked,
            region: None,
        },
        focus,
        flash: FlashControl::Off,
        exposure_stamp: ExposureStamp::Explicit,
        optical_stabilization: OpticalStabilizationControl::VendorDefault,
    }
}

#[cfg(test)]
mod tests {
    use camera_contract::capabilities::Rational;

    use super::*;

    #[test]
    fn secondary_ae_compensation_hits_minus_8_steps_for_one_sixth_ev_step() {
        let support = ExposureCompensationSupport::Supported {
            min_steps: -18,
            max_steps: 18,
            step_ev: Rational {
                numerator: 1,
                denominator: 6,
            },
        };
        // -1.26 / (1/6) = -7.56 -> -8 шагов (-1.33 EV).
        assert_eq!(secondary_vendor_ae_compensation_steps(support), -8);
    }

    #[test]
    fn secondary_ae_compensation_clamps_narrow_range_and_handles_unsupported() {
        let narrow = ExposureCompensationSupport::Supported {
            min_steps: -4,
            max_steps: 4,
            step_ev: Rational {
                numerator: 1,
                denominator: 6,
            },
        };
        assert_eq!(secondary_vendor_ae_compensation_steps(narrow), -4);
        assert_eq!(
            secondary_vendor_ae_compensation_steps(ExposureCompensationSupport::NotSupported),
            0
        );
    }
}
