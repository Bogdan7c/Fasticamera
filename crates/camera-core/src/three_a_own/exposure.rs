//! Исполнитель экспозиции «наш AE по статистике RAW» (сессия 08a, решения 63, 66, 68).
//!
//! Роль: рендер меряет сцену и предлагает «сколько света нужно» ([`ExposureProposal`]); этот
//! исполнитель — «тренер» на стороне движка: принимает предложения, отсеивает устаревшие,
//! следит за мерцанием и строит `ExposurePlan::Sensor` (`AE_MODE_OFF`).
//!
//! # Кто что меняет
//! * [`ExposureController::plan`] — **чистая функция** принятого состояния и контекста. Она
//!   зовётся и в `validate` для кандидатов, поэтому ничего не меняет (проверено тестом).
//! * Принятое состояние меняют только `refresh()` (новое предложение, смена мерцания),
//!   `observe_result()` (детектор мерцания, метка начала потока) и `reset_for_new_stream()`.
//! * План читает «основу» ([`PlanBasis`]-поля `driving_target` и `planned_flicker`), которая
//!   обновляется **только** в `refresh()` и только когда он отвечает `Changed`. Мелкий дрейф
//!   предложений ниже `replan_min_change_ev` запрос не перестраивает и план не двигает.
//!
//! # Память прошлого потока и смена камеры
//! Пока нет предложения нового потока, план стартует с цели из памяти прошлого потока
//! (последнее принятое предложение), иначе из конфига. Память записана в произведении прошлой
//! камеры, поэтому при смене камеры движок, который знает обе, пересчитывает её через
//! `exposure_transfer` ([`ExposureController::carry_memory_to_new_camera`], решения 118 и 126).
//!
//! # Блокировка
//! Исполнитель намерения в `refresh()` не знает. Блокировку ведёт рендер: после
//! `ProposalConvergence::Holding` цель заморожена, и новые предложения с той же целью
//! план не перестраивают (порог `replan_min_change_ev`).

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use camera_contract::auto_exposure::{
    CameraTag, ExposureProduct, ExposureProposal, ExposureProposalChannel, ExposureTrackingPause, ProposalConvergence,
};
use camera_contract::capabilities::FrameDuration;
use camera_contract::capture_result::{CaptureResultMeta, SensorTimestamp};
use camera_contract::flash::PreflashSamples;
use camera_contract::ids::CameraId;
use camera_contract::scene_change::PointObsolete;
use camera_contract::three_a::{
    DirectiveGeneration, FlickerProtectionSetting, LowLightPriority, MainsFrequency, MotionShutterCap, RequestOrigin,
    VideoAutoLowLightFps,
};
use frame_journal::record::ProposalVerdict;

use super::config::OwnExposureConfig;
use super::flicker::FlickerProtection;
use super::plan::{PlanBasis, plan_exposure};
use super::proposal_gate::{GateVerdict, ProposalGate};
use super::proposal_journal::ProposalJournal;
use super::split::LowLightShutterState;
use crate::command::UnsupportedThreeA;
use crate::exposure_provenance::DecisionSource;
use crate::exposure_transfer::ExposureTransfer;
use crate::request_controls::ExposurePlan;
use crate::three_a_control::{ExposureController, ExposureDecision, PlanRefresh, SceneForFlash, ThreeAContext};
use crate::three_a_status::AutoExposureProgress;

/// Наш AE на стороне движка.
pub struct RawStatsExposure {
    config: OwnExposureConfig,
    proposals: ExposureProposalChannel,
    /// Поколение последнего прочитанного из ящика предложения. Переживает смену потока:
    /// ящик хранит последнее значение, и его нельзя читать второй раз.
    seen: Option<DirectiveGeneration>,
    gate: ProposalGate,
    /// Последнее принятое предложение (статус и память); план его не читает.
    accepted: Option<ExposureProposal>,
    /// Цель, по которой построен текущий план; `None` — стартовое значение.
    driving_target: Option<ExposureProduct>,
    /// Кадр замера предложения, которое стало `driving_target`; `None` — цель стартовая или из памяти. Не путать с
    /// `accepted`: тот обновляется и при сдвиге ниже порога, а план при этом остаётся на прежней цели.
    driving_measured_frame: Option<SensorTimestamp>,
    /// Отдача вердиктов о предложениях в журнал (E10: только наблюдает).
    journal: ProposalJournal,
    /// Защита от мерцания: задана человеком (конфиг + частота сети), меняется на лету.
    flicker: FlickerProtection,
    /// Политика частоты в темноте: задана человеком, меняется на лету.
    low_light_priority: LowLightPriority,
    /// Потолок авто-выдержки фото (длительность): задан человеком, меняется на лету.
    photo_auto_max_shutter: Duration,
    /// Принятое состояние гистерезиса «быстрые к/с ↔ длинная выдержка» (обновляется по факту плана).
    low_light_state: LowLightShutterState,
    /// Пауза слежения (например, раздел CALIBRATE).
    pause: ExposureTrackingPause,
    /// Автоснижение FPS в темноте для видео (по умолчанию `Off`).
    video_auto_low_light_fps: VideoAutoLowLightFps,
    /// Потолок авто-выдержки видео ради резкости при движении (по умолчанию потолка нет).
    motion_shutter_cap: MotionShutterCap,
    /// Цель последнего принятого предложения прошлого потока.
    memory: Option<ExposureProduct>,
    /// Стартовая цель из конфига; `None` только при заведомо негодном конфиге (недостижимо
    /// после `validate()`): тогда без предложения и памяти план честно отказывает.
    configured_start: Option<ExposureProduct>,
}

impl RawStatsExposure {
    pub fn new(config: OwnExposureConfig, proposals: ExposureProposalChannel, mains: MainsFrequency) -> Self {
        let flicker = FlickerProtection::new(config.flicker, mains);
        let configured_start = ExposureProduct::from_seconds_iso(config.initial_exposure_seconds_iso).ok();
        Self {
            low_light_priority: config.low_light_priority,
            photo_auto_max_shutter: Duration::from_millis(u64::from(config.photo_auto_max_shutter_ms)),
            low_light_state: LowLightShutterState::FastFrameRate,
            pause: ExposureTrackingPause::Running,
            video_auto_low_light_fps: VideoAutoLowLightFps::Off,
            motion_shutter_cap: MotionShutterCap::Off,
            config,
            proposals,
            seen: None,
            gate: ProposalGate::default(),
            flicker,
            accepted: None,
            driving_target: None,
            driving_measured_frame: None,
            journal: ProposalJournal::default(),
            memory: None,
            configured_start,
        }
    }

    /// Сколько предложений отброшено как относящиеся к прошлому потоку. Счётчик общий:
    /// им можно пользоваться и после того, как исполнитель отдан движку.
    pub fn stale_proposals_counter(&self) -> Arc<AtomicU64> {
        self.gate.stale_counter()
    }

    /// Сколько предложений отброшено как измеренных на другой камере, чем текущий поток (13b). Счётчик общий.
    pub fn foreign_camera_proposals_counter(&self) -> Arc<AtomicU64> {
        self.gate.foreign_camera_counter()
    }

    /// Цель до первого предложения: память прошлого потока, иначе конфиг.
    fn start_target(&self) -> Option<ExposureProduct> {
        self.memory.or(self.configured_start)
    }

    /// Цель, на которой стоит текущий план.
    fn current_target(&self) -> Option<ExposureProduct> {
        self.driving_target.or_else(|| self.start_target())
    }

    fn basis(&self) -> Option<PlanBasis> {
        Some(PlanBasis {
            target: self.current_target()?,
            flicker: self.flicker,
            low_light_priority: self.low_light_priority,
            low_light_state: self.low_light_state,
            photo_auto_max_shutter: self.photo_auto_max_shutter,
            photo_manual_max_shutter: Duration::from_millis(u64::from(self.config.photo_manual_max_shutter_ms)),
            video_auto_low_light_fps: self.video_auto_low_light_fps,
            motion_shutter_cap: self.motion_shutter_cap,
            low_light_hysteresis_ev: self.config.low_light_hysteresis_ev,
            not_reached_tolerance_ev: self.config.not_reached_tolerance_ev,
            shortfall_report_step_ev: self.config.shortfall_report_step_ev,
        })
    }

    /// Принять цель предложения; `Changed`, если она отличается от текущей основы плана
    /// не меньше порога.
    fn adopt(&mut self, proposal: ExposureProposal) -> PlanRefresh {
        self.accepted = Some(proposal);
        let below_threshold = self.current_target().is_some_and(|current| {
            proposal.target.ev_above(current).abs() < f64::from(self.config.replan_min_change_ev)
        });
        if below_threshold {
            return PlanRefresh::Unchanged;
        }
        self.driving_target = Some(proposal.target);
        self.driving_measured_frame = Some(proposal.measured_frame);
        PlanRefresh::Changed
    }

    /// Толкнуть движок: «загляни в `refresh()`». Нужен, когда решение выросло не из ящика
    /// рендера (придержанное предложение дождалось метки потока).
    fn nudge_engine(&self) {
        // Если движок ещё не привязан, толчок пропущен, но ящик сигнала это помнит: `bind`
        // дошлёт получателю один толчок, и движок вызовет `refresh()`.
        let _delivery = self.proposals.refresh_signal().signal();
    }
}

impl ExposureController for RawStatsExposure {
    fn plan(&mut self, context: &ThreeAContext<'_>) -> Result<ExposureDecision, UnsupportedThreeA> {
        // Негодный конфиг без памяти и предложений: честный отказ, движок деградирует сам.
        let basis = self.basis().ok_or(UnsupportedThreeA::ManualSensor)?;
        let mut decision = plan_exposure(&basis, context)?;
        // Чистая функция плана видит только цель; кадр замера, по которому цель принята, знает исполнитель.
        if let DecisionSource::Automatic { measured_frame, .. } = &mut decision.provenance.source {
            *measured_frame = self.driving_measured_frame;
        }
        Ok(decision)
    }

    fn attach_journal(&mut self, sink: frame_journal::JournalSink) {
        self.journal.attach(sink);
    }

    fn observe_result(&mut self, result: &CaptureResultMeta) {
        // Разовые кадры (триггер фокуса, серия) идут с чужими параметрами экспозиции;
        // метку начала потока ставит только повторяющийся запрос. Мерцание из результата
        // (`scene_flicker`) сюда не читается: детектор HAL фиктивный, решение 77.
        if result.three_a.origin != RequestOrigin::Repeating {
            return;
        }
        if let Some(timestamp) = result.sensor_timestamp
            && self.gate.mark_stream_start(timestamp)
        {
            self.nudge_engine();
        }
    }

    fn refresh(&mut self) -> PlanRefresh {
        if let Some((generation, proposal)) = self.proposals.newer_than(self.seen) {
            self.seen = Some(generation);
            if self.pause == ExposureTrackingPause::Paused {
                // На паузе не даём устаревшим предложениям копиться и не меняем цель.
                self.journal.reviewed(&proposal, ProposalVerdict::IgnoredPaused, None);
                return PlanRefresh::Unchanged;
            }
            self.gate.offer(proposal);
        }
        if self.pause == ExposureTrackingPause::Paused {
            return PlanRefresh::Unchanged;
        }
        // Предложение, о котором решают сейчас: после `review` ворота его уже не держат.
        let reviewed = self.gate.held();
        match self.gate.review() {
            GateVerdict::Accepted(proposal) => {
                let target_before = self.current_target();
                let refresh = self.adopt(proposal);
                let verdict = match refresh {
                    PlanRefresh::Changed => ProposalVerdict::AcceptedReplanned,
                    PlanRefresh::Unchanged => ProposalVerdict::AcceptedBelowThreshold,
                };
                self.journal.reviewed(&proposal, verdict, target_before);
                refresh
            }
            GateVerdict::Waiting => {
                if let Some(proposal) = reviewed {
                    self.journal.waiting_for_stream_start(&proposal);
                }
                PlanRefresh::Unchanged
            }
            GateVerdict::RejectedStale => {
                if let Some(proposal) = reviewed {
                    self.journal.reviewed(&proposal, ProposalVerdict::RejectedStale, None);
                }
                PlanRefresh::Unchanged
            }
            GateVerdict::RejectedForeignCamera => {
                if let Some(proposal) = reviewed {
                    self.journal
                        .reviewed(&proposal, ProposalVerdict::RejectedForeignCamera, None);
                }
                PlanRefresh::Unchanged
            }
            GateVerdict::NothingToReview => PlanRefresh::Unchanged,
        }
    }

    fn progress(&self) -> Option<AutoExposureProgress> {
        Some(match self.accepted.map(|proposal| proposal.convergence) {
            None => AutoExposureProgress::AwaitingMeasurement,
            Some(ProposalConvergence::Searching) => AutoExposureProgress::Searching,
            Some(ProposalConvergence::Settled) => AutoExposureProgress::Settled,
            Some(ProposalConvergence::Holding) => AutoExposureProgress::Holding,
        })
    }

    fn foreign_camera_proposals_rejected(&self) -> u64 {
        self.gate.foreign_camera_counter().load(Ordering::Relaxed)
    }

    fn scene_for_flash(&self) -> SceneForFlash {
        match self.accepted {
            Some(proposal) => SceneForFlash::Measured {
                mid_gray_product: proposal.target,
            },
            None => SceneForFlash::NoMeasurement,
        }
    }

    fn preflash_samples_newer_than(
        &self,
        seen: Option<DirectiveGeneration>,
    ) -> Option<(DirectiveGeneration, PreflashSamples)> {
        self.proposals.preflash_newer_than(seen)
    }

    fn point_obsolete_newer_than(
        &self,
        seen: Option<DirectiveGeneration>,
    ) -> Option<(DirectiveGeneration, PointObsolete)> {
        self.proposals.point_obsolete_newer_than(seen)
    }

    fn set_flicker_protection(&mut self, setting: FlickerProtectionSetting) -> PlanRefresh {
        // Целевое произведение «выдержка × ISO» не меняется, меняется только то, как оно делится на выдержку и
        // ISO (кратность выдержки). Предложения рендера и память потока не трогаем: защита их не касается.
        if self.flicker.set(setting) {
            PlanRefresh::Changed
        } else {
            PlanRefresh::Unchanged
        }
    }

    fn set_low_light_priority(&mut self, priority: LowLightPriority) -> PlanRefresh {
        if self.low_light_priority == priority {
            return PlanRefresh::Unchanged;
        }
        self.low_light_priority = priority;
        PlanRefresh::Changed
    }

    fn set_photo_auto_max_shutter(&mut self, max_shutter: Duration) -> PlanRefresh {
        let clamped = max_shutter.min(Duration::from_millis(OwnExposureConfig::MAX_PHOTO_AUTO_SHUTTER_MS));
        if self.photo_auto_max_shutter == clamped {
            return PlanRefresh::Unchanged;
        }
        self.photo_auto_max_shutter = clamped;
        PlanRefresh::Changed
    }

    fn set_exposure_pause(&mut self, pause: ExposureTrackingPause) -> PlanRefresh {
        if self.pause == pause {
            return PlanRefresh::Unchanged;
        }
        self.pause = pause;
        PlanRefresh::Unchanged
    }

    fn set_video_auto_low_light_fps(&mut self, setting: VideoAutoLowLightFps) -> PlanRefresh {
        if self.video_auto_low_light_fps == setting {
            return PlanRefresh::Unchanged;
        }
        self.video_auto_low_light_fps = setting;
        PlanRefresh::Changed
    }

    fn set_video_motion_shutter_cap(&mut self, cap: MotionShutterCap) -> PlanRefresh {
        if self.motion_shutter_cap == cap {
            return PlanRefresh::Unchanged;
        }
        self.motion_shutter_cap = cap;
        PlanRefresh::Changed
    }

    fn photo_manual_max_shutter(&self) -> Duration {
        Duration::from_millis(u64::from(self.config.photo_manual_max_shutter_ms))
    }

    fn note_applied_plan(&mut self, plan: &ExposurePlan, nominal_frame_duration: FrameDuration) {
        let nominal = nominal_frame_duration.as_duration();
        if nominal.is_zero() {
            return;
        }
        if let ExposurePlan::Sensor { exposure_time, .. } = plan {
            self.low_light_state = if exposure_time.duration() > nominal {
                LowLightShutterState::ExtendedShutter
            } else {
                LowLightShutterState::FastFrameRate
            };
        }
    }

    fn reset_for_new_stream(&mut self) {
        if let Some(proposal) = self.accepted.take() {
            self.memory = Some(proposal.target);
        }
        self.driving_target = None;
        self.driving_measured_frame = None;
        self.low_light_state = LowLightShutterState::FastFrameRate;
        self.gate.reset_for_new_stream();
    }

    fn begin_stream_on_camera(&mut self, camera: &CameraId) {
        self.gate.begin_stream_on(CameraTag::of(camera));
    }

    fn carried_scene_target(&self) -> Option<ExposureProduct> {
        self.memory
    }

    fn scene_target_after_transfer(&self, transfer: &ExposureTransfer) -> Option<ExposureProduct> {
        // Тот же итог, что даст `reset_for_new_stream` + `carry_memory_to_new_camera`: последнее принятое
        // предложение прошлого потока, а если его не было, прежняя память.
        let remembered = self.accepted.map(|proposal| proposal.target).or(self.memory)?;
        Some(transfer.apply(remembered))
    }

    /// Память прошлого потока записана в произведении прошлой камеры: новой камере она нужна
    /// пересчитанной, иначе первая экспозиция смещена на разницу чувствительности (решение 126).
    fn carry_memory_to_new_camera(&mut self, transfer: &ExposureTransfer) {
        self.memory = self.memory.map(|remembered| transfer.apply(remembered));
    }
}
