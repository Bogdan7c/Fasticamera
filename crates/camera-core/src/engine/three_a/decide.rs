//! Итоги команд 3A: тап, блокировка, сброс точки, компенсация, профиль, ручные параметры, серия.
//!
//! Правила:
//! * все они меняют только `Desired::three_a` (кроме серии — она разовая и живёт в трекере серии, см. `bracket`);
//! * тап, блокировка и серия нужны идущему потоку: иначе `InvalidState(NotStreaming)`;
//! * тап на камере с фиксированным фокусом **принимается**: меняется точка замера
//!   экспозиции, а фокус честно остаётся `FixedLens`;
//! * кандидат-намерение проверяется исполнителями (`validate_three_a_intent`) до принятия:
//!   отказ — `Unsupported`, желаемое не меняется, обращений к бэкенду нет;
//! * то же значение ещё раз — `AlreadyInState`.

use camera_contract::capabilities::{FrameDuration, RequestCapability};
use camera_contract::control::{
    CaptureIntent, Control, ExposureBias, ExposureTime, Iso, ManualControl, ManualExposureAdjustment,
};
use camera_contract::three_a::{
    AeAfLock, ExposureBracket, MeteringRegion, PointOfInterest, PointRequestId, SensorPoint, ThreeAProfile,
};

use super::super::{CameraEngine, LOG_TARGET};
use super::bracket::BracketRun;
use crate::command::{CommandId, CommandOutcome, InvalidStateReason, UnsupportedCommand, UnsupportedThreeA};
use crate::three_a_control::ThreeAIntent;

impl CameraEngine {
    /// Повторяющийся запрос реально идёт (а не только «хотим поток»).
    pub(in crate::engine) fn is_streaming_now(&self) -> bool {
        self.session.as_ref().is_some_and(|session| session.repeating.is_some())
    }

    /// Регион замера вокруг точки по размеру из конфига; `None` — конфиг не прошёл проверку.
    fn metering_region_at(&self, point: SensorPoint) -> Option<MeteringRegion> {
        MeteringRegion::new(point, self.config.three_a.metering_region_size_fraction)
            .map_err(|error| tracing::error!(target: LOG_TARGET, %error, "размер региона замера из конфига неверен"))
            .ok()
    }

    /// Принять кандидата-намерение, если исполнители согласны.
    fn accept_three_a_intent(&mut self, candidate: ThreeAIntent) -> CommandOutcome {
        if candidate == self.desired.three_a {
            return CommandOutcome::AlreadyInState;
        }
        match self.validate_three_a_intent(&candidate) {
            Ok(()) => {
                self.desired.three_a = candidate;
                CommandOutcome::Accepted
            }
            Err(unsupported) => CommandOutcome::Unsupported(UnsupportedCommand::ThreeA(unsupported)),
        }
    }

    /// Тап (`lock = Unlocked`) или долгий тап (`lock = Locked`) в точке. Номер тапа — номер команды.
    pub(in crate::engine) fn decide_point_of_interest(
        &mut self,
        id: CommandId,
        point: SensorPoint,
        lock: AeAfLock,
    ) -> CommandOutcome {
        if !self.is_streaming_now() {
            return CommandOutcome::InvalidState(InvalidStateReason::NotStreaming);
        }
        let Some(region) = self.metering_region_at(point) else {
            return CommandOutcome::InvalidState(InvalidStateReason::EngineFailed);
        };
        let mut candidate = self.desired.three_a;
        candidate.point = PointOfInterest::Point {
            region,
            request: PointRequestId(id.0),
        };
        candidate.lock = lock;
        self.accept_three_a_intent(candidate)
    }

    pub(in crate::engine) fn decide_reset_point_of_interest(&mut self) -> CommandOutcome {
        let mut candidate = self.desired.three_a;
        candidate.point = PointOfInterest::WholeFrame;
        candidate.lock = AeAfLock::Unlocked;
        self.accept_three_a_intent(candidate)
    }

    pub(in crate::engine) fn decide_set_exposure_bias(&mut self, bias: ExposureBias) -> CommandOutcome {
        let mut candidate = self.desired.three_a;
        candidate.controls.exposure_bias = bias;
        self.accept_three_a_intent(candidate)
    }

    pub(in crate::engine) fn decide_set_three_a_profile(&mut self, profile: ThreeAProfile) -> CommandOutcome {
        let mut candidate = self.desired.three_a;
        candidate.profile = profile;
        self.accept_three_a_intent(candidate)
    }

    pub(in crate::engine) fn decide_apply_controls(&mut self, controls: ManualControl) -> CommandOutcome {
        let mut candidate = self.desired.three_a;
        candidate.controls = controls;
        self.accept_three_a_intent(candidate)
    }

    /// Точечная правка выдержки или ISO: вторая ось, фокус и компенсация EV не меняются.
    pub(in crate::engine) fn decide_adjust_exposure(&mut self, adjustment: ManualExposureAdjustment) -> CommandOutcome {
        let mut candidate = self.desired.three_a;
        match adjustment {
            ManualExposureAdjustment::Shutter { value } => candidate.controls.shutter = value,
            ManualExposureAdjustment::Iso { value } => candidate.controls.iso = value,
            ManualExposureAdjustment::ResetToAuto => {
                candidate.controls.shutter = Control::Auto;
                candidate.controls.iso = Control::Auto;
            }
        }
        self.accept_three_a_intent(candidate)
    }

    /// Серия с брекетингом: нужен идущий поток, ручной сенсор, длина в пределах конфига и
    /// отсутствие незавершённой серии. Принятая серия ждёт отправки в `apply_command_effects`.
    pub(in crate::engine) fn decide_capture_bracket(
        &mut self,
        id: CommandId,
        bracket: &ExposureBracket,
    ) -> CommandOutcome {
        if !self.is_streaming_now() {
            return CommandOutcome::InvalidState(InvalidStateReason::NotStreaming);
        }
        // Серия и вспышка делят повторяющийся запрос и сроки: одновременно нельзя.
        if self.flash.in_progress() {
            return CommandOutcome::InvalidState(InvalidStateReason::FlashInProgress);
        }
        if self.three_a.bracket.is_some() {
            return CommandOutcome::InvalidState(InvalidStateReason::BracketInProgress);
        }
        let has_manual_sensor = self
            .planning_capabilities()
            .is_some_and(|capabilities| capabilities.has_capability(RequestCapability::ManualSensor));
        if !has_manual_sensor {
            return CommandOutcome::Unsupported(UnsupportedCommand::ThreeA(UnsupportedThreeA::ManualSensor));
        }
        // Команда несёт уже собранную серию, а предел мог быть другим при сборке: проверяем по конфигу движка.
        if bracket.frames().len() > self.config.three_a.max_bracket_frames {
            return CommandOutcome::Unsupported(UnsupportedCommand::ThreeA(UnsupportedThreeA::BracketTooLong));
        }
        self.three_a.bracket = Some(BracketRun::accepted(
            camera_contract::three_a::BurstId(id.0),
            bracket.clone(),
        ));
        CommandOutcome::Accepted
    }

    /// Смена камеры: точка и блокировка относились к прошлой камере (оценка по iOS, конфиг).
    pub(in crate::engine) fn reset_point_for_camera_change(&mut self) {
        if self.config.three_a.reset_point_on_camera_switch {
            // Журнал: точка снята сменой камеры (если она была).
            if let PointOfInterest::Point { request, .. } = self.desired.three_a.point {
                self.journal.point_released_by_camera_switch(request);
            }
            self.desired.three_a.point = PointOfInterest::WholeFrame;
            self.desired.three_a.lock = AeAfLock::Unlocked;
        }
    }

    /// При переключении камеры (`.6 ↔ 1 ↔ фронт`) ручные выдержка и ISO честно поджимаются
    /// в диапазон новой камеры, а оси на `Auto` остаются `Auto`.
    pub(in crate::engine) fn clamp_manual_exposure_for_camera_change(&mut self) {
        let Some(camera_id) = self.desired_camera_id() else {
            return;
        };
        let Some(descriptor) = self.catalog.camera(&camera_id) else {
            return;
        };
        let Some((iso_range, shutter_range)) =
            crate::three_a_exposure_limits::manual_sensor_ranges(&descriptor.capabilities)
        else {
            return;
        };
        let controls = &mut self.desired.three_a.controls;
        if let Control::Manual(iso) = controls.iso {
            let clamped = iso.value().clamp(iso_range.min, iso_range.max);
            if let Ok(next_iso) = Iso::new(clamped) {
                controls.iso = Control::Manual(next_iso);
            }
        }
        if let Control::Manual(shutter) = controls.shutter {
            let video_locked = self.desired.streaming == Some(CaptureIntent::VideoRecord)
                || self.desired.three_a.profile == ThreeAProfile::Video;
            let policy = if video_locked {
                crate::three_a_exposure_limits::ShutterCapPolicy::StrictFrameDuration
            } else {
                crate::three_a_exposure_limits::ShutterCapPolicy::PhotoManual {
                    preview_cap: self.three_a.photo_manual_max_shutter(),
                }
            };
            let stream_frame_duration = self
                .desired
                .mode
                .map_or_else(|| FrameDuration::from_nanos(0), |mode| mode.frame_rate.frame_duration());
            let max_shutter =
                crate::three_a_exposure_limits::longest_usable_shutter(shutter_range, stream_frame_duration, policy);
            let clamped = shutter.duration().clamp(shutter_range.shortest, max_shutter);
            if let Ok(next_shutter) = ExposureTime::new(clamped) {
                controls.shutter = Control::Manual(next_shutter);
            }
        }
    }
}
