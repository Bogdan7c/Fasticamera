//! Журнал слоя «Обработка и зум» на стороне сессии камеры: параметры ISP, план зума, смена потока.
//!
//! Сессия — единственное место, где рядом лежат кэш параметров (`params`), книга планов (`frame_plans`), поколение
//! потока и журнал. Она лишь несёт факты владельцев в журнал и ничего не решает (E10). Перевод фактов в метки
//! записей — `journal/processing.rs`.

use camera_contract::frame_passport::RawFramePassport;
use frame_journal::record::{ParamChange, ProcessingParamsEffect, ProcessingParamsFailure, StreamChangeCause};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::exposure::ExposureGain;
use isp_model::params::IspParams;
use isp_vulkan::viewfinder::{IspStage, IspStageSet, PreviewGridPlan};
use raw_frame_stream::RawFrameLease;

use super::CameraSession;
use super::prepare::frame_identity;
use crate::video_zoom_plan::PlanKind;
use crate::viewfinder::AwbFrameIdentity;
use crate::vulkan_backend::camera::isp_params::{
    ParamsDecision, ParamsFailure, ParamsOutcome, ParamsUnavailable, StageSetChange,
};
use crate::vulkan_backend::camera::journal::processing::{
    ParamsRecordReason, PlanOrigin, ResolvedParamsFacts, StreamChangeFacts, ZoomPlanFacts,
};

impl CameraSession {
    /// Итог подготовки параметров кадра уходит в журнал: пересчёт или смена набора стадий ISP — запись
    /// `processing_params` (слой «Обработка и зум»), отказ — событие основы `processing_params_failed`. Без пересчёта и
    /// без смены набора (`Unchanged`) ничего не пишется: обработка та же.
    ///
    /// Набор стадий называется на КАЖДОМ обработанном кадре независимо от слоя журнала (его память — чистое наблюдение,
    /// E10): иначе смена набора при выключенном слое «всплыла» бы записью при его включении. Смена набора без пересчёта
    /// параметров даёт запись `stages_changed` (`changed = [stages]`); она НЕ пересчёт и в счётчик `params_resolved` не входит.
    ///
    /// Повтор состояния (FR36): на первом обработанном кадре каждого нового файла журнала и на первом кадре после
    /// включения слоя камера САМА пишет полную запись `processing_params` (причины `journal_file_start`, `layer_enabled`,
    /// `changed = []`): файл начинается с предыстории в пару секунд, и без повтора в нём не сказано, какая обработка
    /// действует. Решает память журнала (`journal/processing_repeat.rs`); повтор не меняет ни кэш параметров, ни счётчики
    /// диагностики и не работает при выключенном слое.
    pub(super) fn journal_params_decision(
        &mut self,
        lease: &RawFrameLease,
        decision: &ParamsDecision,
        white: Chromaticity,
        exposure_gain: ExposureGain,
    ) {
        let resolve_changes = self.params.last_resolve_changes();
        let applied = self.note_applied_stages(&decision.outcome);
        let stage_changed = applied.is_some_and(|applied| applied.change == StageSetChange::Changed);
        let frame = frame_identity(lease);
        // Свой повод записать параметры: пересчёт — всегда (со сменой набора, если она на этом же кадре), иначе — только
        // смена набора. Без повода запись всё равно возможна: журналу может быть должен ПОВТОР состояния (первый кадр нового
        // файла или после включения слоя) — решает память журнала (`journal/processing_repeat.rs`).
        let reason = match &decision.outcome {
            ParamsOutcome::Resolved if stage_changed => ParamsRecordReason::Resolved {
                changed: resolve_changes.with(ParamChange::Stages),
            },
            ParamsOutcome::Resolved => ParamsRecordReason::Resolved {
                changed: resolve_changes,
            },
            ParamsOutcome::Unchanged | ParamsOutcome::ReusedAfterFailure(_) if stage_changed => {
                ParamsRecordReason::StagesChanged
            }
            ParamsOutcome::Unchanged | ParamsOutcome::ReusedAfterFailure(_) | ParamsOutcome::Unavailable(_) => {
                ParamsRecordReason::NoReasonOfItsOwn
            }
        };
        // Параметров нет (`Unavailable`) или кадр не обрабатывается: записывать нечего, повтор подождёт обработанного кадра.
        if let (Some(applied), Some(params)) = (applied, self.params.current()) {
            let look_fingerprint = || self.params.look_fingerprint();
            self.viewfinder.journal_mut().note_processing_params(
                frame,
                ResolvedParamsFacts {
                    reason,
                    params,
                    white,
                    exposure_gain,
                    stages: applied.set,
                    look_fingerprint: &look_fingerprint,
                },
            );
        }
        let journal = self.viewfinder.journal();
        match &decision.outcome {
            ParamsOutcome::Unchanged | ParamsOutcome::Resolved => {}
            ParamsOutcome::ReusedAfterFailure(failure) => {
                journal.note_params_failed(frame, failure_label(failure), ProcessingParamsEffect::ReusedPrevious);
            }
            ParamsOutcome::Unavailable(unavailable) => {
                let reason = match unavailable {
                    ParamsUnavailable::NoMetadataYet => ProcessingParamsFailure::NoMetadataYet,
                    ParamsUnavailable::Failed(failure) => failure_label(failure),
                };
                journal.note_params_failed(frame, reason, ProcessingParamsEffect::FrameDropped);
            }
        }
    }

    /// Набор стадий ISP, с которым обрабатывается кадр с параметрами `params`.
    ///
    /// * Видеоцепочка (`active_chain_spec`) — фиксированный продуктовый проход: настроенный набор (`SetIspStages`, замер
    ///   «цены стадии») на неё НЕ действует, кроме статистики AWB, которую цепочка берёт у переднего прохода. Применён
    ///   `IspStageSet::ALL` (со статистикой AWB, если она настроена).
    /// * Видоискатель без цепочки (`Fused`, `CleanedMosaic`) считает с настроенным набором `settings.stages`.
    /// * В обоих случаях решения параметров вырезают стадии (нет калибровки — нет виньетирования, нет таблицы вида — нет
    ///   `look_lut`): правило одно на ключ варианта шейдера и на журнал — `IspStageSet::resolved_for_params`.
    /// * Расписание статистики AWB по кадрам (`effective_stages`: часть кадров считает без неё) в набор НЕ входит: оно
    ///   меняется каждый период и превратило бы каждый период в «смену набора».
    fn applied_isp_stages(&self, params: &IspParams) -> IspStageSet {
        let configured = if self.video_path.active_chain_spec().is_some() {
            let chain = IspStageSet::ALL;
            if self.settings.stages.contains(IspStage::AwbStatistics) {
                chain
            } else {
                chain.without(IspStage::AwbStatistics)
            }
        } else {
            self.settings.stages
        };
        configured.resolved_for_params(params)
    }

    /// Называет набор стадий кадра после подготовки параметров. `None` — кадр не обрабатывается (параметров нет): набор не
    /// называется, память о прошлом не трогается. Память стирается вместе с потоком (владелец — кэш параметров), а на
    /// первом кадре потока смены нет (`FirstInStream`): поток объявлен записью с `stream`.
    fn note_applied_stages(&mut self, outcome: &ParamsOutcome) -> Option<AppliedStages> {
        if matches!(outcome, ParamsOutcome::Unavailable(_)) {
            return None;
        }
        let set = self.applied_isp_stages(self.params.current()?);
        let change = self.params.note_applied_stages(set)?;
        Some(AppliedStages { set, change })
    }

    /// План зума, с которым собирается шаг видео, уходит в журнал (`zoom_plan`, при смене вида ещё `zoom_plan_changed`).
    /// Книга планов запоминает вид отданного плана (она его владелец и сбрасывает вместе с автоматом). `switches` в
    /// записи — счётчик селектора на МОМЕНТ ЗАПИСИ: селектор считает смены при приёме кадра, а запись идёт позже, на
    /// глубину упреждения, поэтому счётчик может опережать уже записанные `zoom_plan_changed`.
    pub(super) fn journal_zoom_plan(
        &mut self,
        frame: AwbFrameIdentity,
        kind: PlanKind,
        origin: PlanOrigin,
        plan: PreviewGridPlan,
        zoom_ratio: f32,
    ) {
        let previous_kind = self.frame_plans.note_reported_kind(kind);
        let switches = self.frame_plans.switches();
        self.viewfinder.journal().note_zoom_plan(
            frame,
            ZoomPlanFacts {
                kind,
                origin,
                plan,
                zoom_ratio,
                switches,
            },
            previous_kind,
        );
    }

    /// Пришёл кадр с паспортом потока, которого сессия ещё не знала: поколение выросло (`stream_change`, ключ —
    /// этот кадр).
    pub(super) fn journal_new_stream_generation(&self, passport: &RawFramePassport, frame: AwbFrameIdentity) {
        self.viewfinder.journal().note_stream_change(StreamChangeFacts {
            generation: self.stream_generation.0,
            camera: Some(&passport.stream.camera),
            cause: StreamChangeCause::NewPassport,
            first_frame: Some(frame),
        });
    }

    /// Поток стал неактивным, и поколение выросло (`stream_change` без кадра). Вызывается только на переходе
    /// «был активен → неактивен»: повторные опросы неактивного потока записей не плодят.
    pub(super) fn journal_stream_went_inactive(&self) {
        self.viewfinder.journal().note_stream_change(StreamChangeFacts {
            generation: self.stream_generation.0,
            camera: None,
            cause: StreamChangeCause::StreamInactive,
            first_frame: None,
        });
    }
}

/// Набор стадий кадра и его отличие от прошлого названного набора потока.
#[derive(Debug, Clone, Copy)]
struct AppliedStages {
    set: IspStageSet,
    change: StageSetChange,
}

/// Причина отказа параметров в словаре события.
fn failure_label(failure: &ParamsFailure) -> ProcessingParamsFailure {
    match failure {
        ParamsFailure::Sensor(_) => ProcessingParamsFailure::Sensor,
        ParamsFailure::InvalidNeutral(_) => ProcessingParamsFailure::InvalidNeutral,
        ParamsFailure::Levels(_) => ProcessingParamsFailure::Levels,
        ParamsFailure::Resolve(_) => ProcessingParamsFailure::Resolve,
    }
}
