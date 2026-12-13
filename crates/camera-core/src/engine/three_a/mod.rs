//! Автоматика 3A внутри движка (сессия 08): тап и блокировка, ручные параметры, серии,
//! указание баланса белого.
//!
//! Движок остаётся уровневым: команды меняют **намерение** (`Desired::three_a`), а
//! `reconcile` сводит его с реальным запросом HAL. Исполнители (`ExposureController`,
//! `FocusController`) решают, *как* выполнить намерение на этой камере; движок только:
//! * чисто объединяет их планы в `RequestControls` ([`planning`]);
//! * перестраивает повторяющийся запрос, если план изменился, и отправляет разовый триггер;
//! * передаёт им результаты кадров, ведёт таймер тапа ([`results`]);
//! * ведёт серии с брекетингом ([`bracket`]).
//!
//! Белая сюда не входит: её владелец — `engine/white`, и он живёт вне `Desired`.
//!
//! Раскладка файлов: `decide` — итоги команд, `planning` — план запроса, `results` — результаты
//! и таймеры, `bracket` — серии, `point_release` — снятие точки тапа самим движком (решение 241).

mod bracket;
mod decide;
mod exposure_carry;
mod exposure_directive;
mod flash_access;
mod planning;
pub(in crate::engine) mod point_release;
mod results;

use std::time::Instant;

use crate::flash_status::FlashStatus;
use camera_contract::auto_exposure::ExposureDirective;
use camera_contract::three_a::{DirectiveSlot, PointRequestId};
pub(in crate::engine) use planning::PlannedRequest;

use crate::three_a_control::{ExposureController, FocusController, ThreeAIntent};
use crate::three_a_status::{
    AutoExposureProgress, ControlAdjustment, FocusProgress, LastThreeAResult, ThreeACounters, ThreeAStatus,
};
use crate::white::WhiteStatus;
use bracket::BracketRun;
use exposure_directive::{ExposurePublisher, refine_progress};

/// Всё состояние 3A, которым владеет движок, кроме самого намерения (оно в `Desired`).
pub(super) struct ThreeAEngine {
    exposure: Box<dyn ExposureController>,
    focus: Box<dyn FocusController>,
    exposure_directive: ExposurePublisher,
    /// Камера, на которой стартовал последний поток: в её произведении записана память исполнителя
    /// экспозиции (см. `exposure_carry`).
    exposure_camera: Option<camera_contract::ids::CameraId>,
    /// Поправки ручных значений, как их видит снимок.
    adjustments: Vec<ControlAdjustment>,
    /// Что уже объявлено событием `ControlsAdjusted` (чтобы не повторять то же самое).
    announced_adjustments: Vec<ControlAdjustment>,
    last_result: Option<LastThreeAResult>,
    counters: ThreeACounters,
    /// До какого срока ждём итога этого тапа.
    focus_settle_deadline: Option<(PointRequestId, Instant)>,
    /// Серия, ожидающая отправки или результатов (одна за раз).
    bracket: Option<BracketRun>,
    /// Поколение наблюдения «точка устарела», которое движок уже разобрал (см. `point_release`).
    point_obsolete_seen: Option<camera_contract::three_a::DirectiveGeneration>,
}

impl ThreeAEngine {
    pub(super) fn new(
        exposure: Box<dyn ExposureController>,
        focus: Box<dyn FocusController>,
        exposure_directives: DirectiveSlot<ExposureDirective>,
        initial_intent: &ThreeAIntent,
    ) -> Self {
        let mut exposure_directive = ExposurePublisher::new(exposure_directives);
        exposure_directive.publish_if_changed(initial_intent, None);
        Self {
            exposure,
            focus,
            exposure_directive,
            exposure_camera: None,
            adjustments: Vec::new(),
            announced_adjustments: Vec::new(),
            last_result: None,
            counters: ThreeACounters::default(),
            focus_settle_deadline: None,
            bracket: None,
            point_obsolete_seen: None,
        }
    }

    /// Снимок для [`crate::CameraStatus`]: намерение берётся из желаемого состояния.
    pub(super) fn status(&self, intent: &ThreeAIntent) -> ThreeAStatus {
        ThreeAStatus {
            point: intent.point,
            lock: intent.lock,
            profile: intent.profile,
            focus: self.focus.progress(),
            auto_exposure: self.auto_exposure_progress(intent),
            controls: intent.controls,
            adjustments: self.adjustments.clone(),
            last_result: self.last_result,
            counters: ThreeACounters {
                // Счётчик ведёт исполнитель экспозиции (он единственный знает про чужие предложения).
                ae_foreign_camera_proposals_rejected: self.exposure.foreign_camera_proposals_rejected(),
                ..self.counters
            },
            // Вспышку собирает `CameraEngine::status`: статусу нужны возможности камеры и поток.
            flash: FlashStatus::default(),
            // Потолок авто-выдержки фото хранит `CameraEngine` и подставляет в `three_a_status`.
            photo_auto_max_shutter: std::time::Duration::ZERO,
            photo_manual_max_shutter: self.exposure.photo_manual_max_shutter(),
            // Белую собирает `CameraEngine::status`: её владелец — не 3A.
            white: WhiteStatus::initial(),
        }
    }

    /// Ближайший срок таймеров 3A (итог тапа, результаты серии).
    pub(in crate::engine) fn next_deadline(&self) -> Option<Instant> {
        let focus = self.focus_settle_deadline.map(|(_, deadline)| deadline);
        let bracket = self.bracket.as_ref().and_then(BracketRun::deadline);
        [focus, bracket].into_iter().flatten().min()
    }

    /// Есть ли активная серия с брекетингом (пока не завершена, сбрасывать очередь нельзя).
    pub(in crate::engine) fn has_active_bracket(&self) -> bool {
        self.bracket.is_some()
    }

    /// Состояние нашего AE для снимка (см. [`refine_progress`]).
    fn auto_exposure_progress(&self, intent: &ThreeAIntent) -> Option<AutoExposureProgress> {
        refine_progress(
            self.exposure.progress(),
            &intent.controls,
            intent.lock,
            &self.adjustments,
        )
    }

    /// Подключить приёмник журнала исполнителю экспозиции: вердикты о предложениях он пишет сам, там же, где считает
    /// счётчики отсева.
    pub(in crate::engine) fn attach_journal(&mut self, sink: frame_journal::JournalSink) {
        self.exposure.attach_journal(sink);
    }

    /// Что сейчас делает фокус (для журнала).
    pub(in crate::engine) fn focus_progress(&self) -> FocusProgress {
        self.focus.progress()
    }

    /// Последний результат кадра, который видел движок (`None` — потока нет или результатов ещё не было).
    pub(in crate::engine) fn last_seen_result(&self) -> Option<LastThreeAResult> {
        self.last_result
    }

    /// Выбор человека «Выкл / 50 Гц / 60 Гц» — исполнителю экспозиции (наш AE меняет кратность выдержки).
    pub(in crate::engine) fn set_flicker_protection(
        &mut self,
        setting: camera_contract::three_a::FlickerProtectionSetting,
    ) -> crate::three_a_control::PlanRefresh {
        self.exposure.set_flicker_protection(setting)
    }

    /// Выбор человека «сначала 60 к/с / сначала выдержка» — исполнителю экспозиции.
    pub(in crate::engine) fn set_low_light_priority(
        &mut self,
        priority: camera_contract::three_a::LowLightPriority,
    ) -> crate::three_a_control::PlanRefresh {
        self.exposure.set_low_light_priority(priority)
    }

    /// Потолок авто-выдержки фото — исполнителю экспозиции.
    pub(in crate::engine) fn set_photo_auto_max_shutter(
        &mut self,
        max_shutter: std::time::Duration,
    ) -> crate::three_a_control::PlanRefresh {
        self.exposure.set_photo_auto_max_shutter(max_shutter)
    }

    /// Потолок ручной выдержки фото-превью (сессия 08e).
    pub(in crate::engine) fn photo_manual_max_shutter(&self) -> std::time::Duration {
        self.exposure.photo_manual_max_shutter()
    }

    /// Пауза слежения нашего AE (раздел CALIBRATE) — в ящик рендера и исполнителю.
    pub(in crate::engine) fn set_exposure_pause(
        &mut self,
        pause: camera_contract::auto_exposure::ExposureTrackingPause,
    ) -> crate::three_a_control::PlanRefresh {
        self.exposure_directive.update_pause(pause);
        self.exposure.set_exposure_pause(pause)
    }

    /// Разрешено ли в видеорежиме снижать FPS в темноте (`Auto Low Light FPS`, по умолчанию `Off`).
    pub(in crate::engine) fn set_video_auto_low_light_fps(
        &mut self,
        setting: camera_contract::three_a::VideoAutoLowLightFps,
    ) -> crate::three_a_control::PlanRefresh {
        self.exposure.set_video_auto_low_light_fps(setting)
    }

    /// Потолок авто-выдержки видео ради резкости при движении (`Action` / `Horizon`); вендорский AE его игнорирует.
    pub(in crate::engine) fn set_video_motion_shutter_cap(
        &mut self,
        cap: camera_contract::three_a::MotionShutterCap,
    ) -> crate::three_a_control::PlanRefresh {
        self.exposure.set_video_motion_shutter_cap(cap)
    }

    /// Намерение могло измениться командой без пересборки запроса — донести его до рендера.
    pub(super) fn publish_exposure_intent(&mut self, intent: &ThreeAIntent) {
        self.exposure_directive.publish_intent_keeping_applied(intent);
    }
}
