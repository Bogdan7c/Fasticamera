//! Записи слоя «Обработка и зум» (сессия 04): параметры ISP, план зума, смена потока, сбой параметров.
//!
//! # Правила
//! * отдача слоя — только через `JournalSink::emit_processing_zoom(|| …)` (слой выключен — `make` не вызывается),
//!   сбой параметров — событие основы через `emit_base` (виден при любом наборе слоёв, FR4);
//! * здесь только ПЕРЕВОД фактов владельцев в метки и числа записи: что изменилось в параметрах считает
//!   `IspParamsCache` (`isp_params/change.rs`), какой план выбран — `FramePlanBook`/`ZoomPlanSelector`, поколение
//!   потока ведёт сессия (E10: журнал ничего не решает и ничего не возвращает);
//! * метки — `snake_case` строки продюсера (`StaticLabel`), словарей типов `isp-model` журнал не знает; набор стадий ISP
//!   переводится по закрытому словарю журнала (`ProcessingStage`) исчерпывающим `match` по `IspStage`: новая стадия не
//!   соберётся, пока её не назовут;
//! * отпечаток вида считается только внутри `make` включённого слоя (владелец отдаёт функцию, а не число).

use camera_contract::geometry::PixelRect;
use camera_contract::ids::CameraId;
use frame_journal::record::{
    BaseRecord, CAMERA_ID_CAPACITY, EventRecord, InlineText, LookFingerprint, ParamChange, ParamChangeSet,
    ProcessingParamsCause, ProcessingParamsEffect, ProcessingParamsFailure, ProcessingParamsRecord,
    ProcessingRecordError, ProcessingStage, ProcessingStageSet, ProcessingZoomRecord, StaticLabel, StreamChangeCause,
    StreamChangeRecord, ZoomPlanChangedRecord, ZoomPlanKind, ZoomPlanRecord, ZoomPlanSource, ZoomSampling,
};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::exposure::ExposureGain;
use isp_model::image::DisplayGamut;
use isp_model::lens_shading::{LensShadingSkipReason, LensShadingStep};
use isp_model::output::OutputTransfer;
use isp_model::params::IspParams;
use isp_model::tone::base::ResolvedToneBase;
use isp_vulkan::viewfinder::{IspStage, IspStageSet, PreviewGridPlan, PreviewSamplingMode};

use super::RenderJournal;
use crate::video_zoom_plan::PlanKind;
use crate::viewfinder::AwbFrameIdentity;

/// Собственный повод камеры записать `processing_params` на этом кадре.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum ParamsRecordReason {
    /// Параметры пересчитаны; `changed` — входы пересчёта (`IspParamsCache::last_resolve_changes`), на том же кадре мог
    /// сменить и набор стадий (`stages` в `changed`). Причина записи — `resolved`.
    Resolved { changed: ParamChangeSet },
    /// Параметры не пересчитывались, сменился набор стадий. Причина записи — `stages_changed`, `changed == [stages]`.
    StagesChanged,
    /// Своего повода нет: запись нужна, только если камера должна журналу повтор состояния (первый кадр нового файла
    /// журнала или первый кадр после включения слоя, FR36).
    NoReasonOfItsOwn,
}

/// Что владельцы знают об обработке кадра в момент записи `processing_params`: пересчёт параметров, смена набора
/// стадий ISP при прежних параметрах или повтор состояния для нового файла журнала.
pub(in crate::vulkan_backend::camera) struct ResolvedParamsFacts<'a> {
    /// Повод записи (определяет `cause` и `changed`). Запись с любым поводом несёт ПОЛНЫЕ значения ниже.
    pub reason: ParamsRecordReason,
    /// Параметры, которые только что посчитаны.
    pub params: &'a IspParams,
    /// Белая точка, под которую они посчитаны (то, что решил владелец белой, а не восстановленная оценка).
    pub white: Chromaticity,
    /// Подтяжка экспозиции нашим AE, с которой посчитаны параметры.
    pub exposure_gain: ExposureGain,
    /// Набор стадий ISP, применённый к кадру (решает владелец набора, `session/applied_stages.rs`).
    pub stages: IspStageSet,
    /// Отпечаток вида в силе (`IspParamsCache::look_fingerprint`). Функция, а не число: хеш и копия настроек вида
    /// делаются только когда слой включён и запись собирается.
    pub look_fingerprint: &'a dyn Fn() -> u64,
}

/// Откуда взят план зума шага (`zoom_plan.source`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera) enum PlanOrigin {
    /// План выбран при приёме кадра и приехал с ним из книги.
    IngestBook,
    /// Кадр не проходил приём: взят план ближайшего выданного кадра потока.
    Neighbour,
    /// Соседей нет: широкий план по спецификации цепочки.
    ChainDefault,
}

/// План зума, с которым собран шаг видео.
#[derive(Debug, Clone, Copy)]
pub(in crate::vulkan_backend::camera) struct ZoomPlanFacts {
    pub kind: PlanKind,
    pub origin: PlanOrigin,
    pub plan: PreviewGridPlan,
    /// Коэффициент зума применённого кадрирования (как у действия `zoom`).
    pub zoom_ratio: f32,
    /// Счётчик смен селектора в момент записи: он растёт при приёме кадра и может опережать записанные смены на глубину
    /// упреждения (см. `ZoomPlanRecord::switches`).
    pub switches: u64,
}

/// Новое поколение потока.
pub(in crate::vulkan_backend::camera) struct StreamChangeFacts<'a> {
    pub generation: u64,
    pub camera: Option<&'a CameraId>,
    pub cause: StreamChangeCause,
    /// Первый кадр нового поколения; у `stream_inactive` кадра нет.
    pub first_frame: Option<AwbFrameIdentity>,
}

impl RenderJournal {
    /// Запись `processing_params` с полными значениями: параметры пересчитаны, сменился набор стадий, либо камера
    /// ПОВТОРЯЕТ состояние для нового файла журнала / после включения слоя (FR36; память «что записано для какого файла» —
    /// `processing_repeat`). Слой выключен — ни одно число не собирается, номер файла не читается.
    ///
    /// Приоритет: у кадра с собственным поводом (`Resolved`, `StagesChanged`) запись ОДНА, с причиной этого повода: она
    /// уже несёт полное состояние и гасит повтор. Повтор (`NoReasonOfItsOwn`) пишется, только когда он должен журналу.
    pub(in crate::vulkan_backend::camera) fn note_processing_params(
        &mut self,
        frame: AwbFrameIdentity,
        facts: ResolvedParamsFacts<'_>,
    ) {
        let Some(check) = self.processing_params_repeat.check(&self.sink) else {
            return;
        };
        let (cause, changed) = match (facts.reason, check.owed) {
            (ParamsRecordReason::Resolved { changed }, _) => (ProcessingParamsCause::Resolved, changed),
            (ParamsRecordReason::StagesChanged, _) => (
                ProcessingParamsCause::StagesChanged,
                ParamChangeSet::empty().with(ParamChange::Stages),
            ),
            (ParamsRecordReason::NoReasonOfItsOwn, Some(owed)) => (owed, ParamChangeSet::empty()),
            (ParamsRecordReason::NoReasonOfItsOwn, None) => return,
        };
        self.sink.emit_processing_zoom(|| {
            let params = facts.params;
            Ok(ProcessingZoomRecord::ProcessingParams(ProcessingParamsRecord {
                seq: frame.sequence,
                sensor_ns: frame.sensor_timestamp_nanos,
                cause,
                changed,
                white_xy: [facts.white.x as f32, facts.white.y as f32],
                wb_gains: params.white_balance.as_array(),
                black: params.levels.black_pattern(),
                white_level: params.levels.white(),
                // Матрица камеры → XYZ D50 (та, что идёт в шейдер первой: DNG-цвет сенсора после баланса белого);
                // вторая матрица (XYZ → охват экрана) определяется охватом и отдельным полем не нужна.
                ccm: flatten_rows(&params.color.camera_to_xyz_d50().rows),
                gamut: gamut_label(params.color.gamut()),
                output_profile: output_profile_label(params),
                tone_base: tone_base_label(&params.tone_base),
                exposure_gain: facts.exposure_gain.multiplier(),
                lens_shading: lens_shading_label(&params.lens_shading),
                stages: stage_set_of(facts.stages),
                look_fingerprint: LookFingerprint((facts.look_fingerprint)()),
            }))
        });
        self.processing_params_repeat.note_written(check);
    }

    /// Параметров кадра нет или взяты прежние из-за отказа: событие основы `processing_params_failed` (FR4).
    pub(in crate::vulkan_backend::camera) fn note_params_failed(
        &self,
        frame: AwbFrameIdentity,
        reason: ProcessingParamsFailure,
        effect: ProcessingParamsEffect,
    ) {
        self.sink.emit_base(|| {
            BaseRecord::Event(EventRecord::ProcessingParamsFailed {
                seq: frame.sequence,
                sensor_ns: frame.sensor_timestamp_nanos,
                reason,
                effect,
            })
        });
    }

    /// План зума шага видео (`zoom_plan`) и, если вид плана сменился против прошлого шага, `zoom_plan_changed`.
    /// `previous_kind` — вид прошлого отданного плана (его хранит владелец плана, `FramePlanBook`); `None` — первый
    /// шаг после создания автомата, смены быть не может.
    pub(in crate::vulkan_backend::camera) fn note_zoom_plan(
        &self,
        frame: AwbFrameIdentity,
        facts: ZoomPlanFacts,
        previous_kind: Option<PlanKind>,
    ) {
        self.sink
            .emit_processing_zoom(|| Ok(ProcessingZoomRecord::ZoomPlan(zoom_plan_record(frame, facts))));
        if let Some(previous) = previous_kind.filter(|previous| *previous != facts.kind) {
            self.sink.emit_processing_zoom(|| {
                Ok(ProcessingZoomRecord::ZoomPlanChanged(ZoomPlanChangedRecord {
                    seq: frame.sequence,
                    sensor_ns: frame.sensor_timestamp_nanos,
                    from: zoom_kind_of(previous),
                    to: zoom_kind_of(facts.kind),
                    switches: facts.switches,
                }))
            });
        }
    }

    /// Поколение потока выросло (`stream_change`). Идентификатор камеры длиннее встроенного текста — запись
    /// считается потерянной на полосе `processing` (журнал не молчит), а не обрезается.
    pub(in crate::vulkan_backend::camera) fn note_stream_change(&self, facts: StreamChangeFacts<'_>) {
        self.sink.emit_processing_zoom(|| {
            let camera = facts
                .camera
                .map(|camera| InlineText::<CAMERA_ID_CAPACITY>::new(camera.as_str()))
                .transpose()
                .map_err(ProcessingRecordError::from)?;
            Ok(ProcessingZoomRecord::StreamChange(StreamChangeRecord {
                generation: facts.generation,
                camera,
                cause: facts.cause,
                seq: facts.first_frame.map(|frame| frame.sequence),
                sensor_ns: facts.first_frame.map(|frame| frame.sensor_timestamp_nanos),
            }))
        });
    }
}

/// Запись `zoom_plan` из фактов шага.
fn zoom_plan_record(frame: AwbFrameIdentity, facts: ZoomPlanFacts) -> ZoomPlanRecord {
    let plan = facts.plan;
    ZoomPlanRecord {
        seq: frame.sequence,
        sensor_ns: frame.sensor_timestamp_nanos,
        kind: zoom_kind_of(facts.kind),
        source: match facts.origin {
            PlanOrigin::IngestBook => ZoomPlanSource::IngestBook,
            PlanOrigin::Neighbour => ZoomPlanSource::Neighbour,
            PlanOrigin::ChainDefault => ZoomPlanSource::ChainDefault,
        },
        sampling: match plan.sampling {
            PreviewSamplingMode::Native1x1 => ZoomSampling::Native,
            PreviewSamplingMode::AreaBox { .. } => ZoomSampling::AreaBox,
        },
        crop: crop_of(plan.source_crop),
        output_cells: [plan.output_cells.width, plan.output_cells.height],
        // Шаг чтения плана: пикселей сенсора на пиксель файла, в тысячных (насыщение: шаг конечен и мал).
        read_step_milli: milli_of(plan.sensor_px_per_preview_cell.0 / 2.0),
        zoom: facts.zoom_ratio,
        switches: facts.switches,
    }
}

/// Вид плана записи.
fn zoom_kind_of(kind: PlanKind) -> ZoomPlanKind {
    match kind {
        PlanKind::Wide => ZoomPlanKind::Wide,
        PlanKind::Sharp => ZoomPlanKind::Sharp,
    }
}

/// Кроп `[x, y, ширина, высота]` пикселей сенсора.
fn crop_of(crop: PixelRect) -> [f32; 4] {
    [
        crop.left as f32,
        crop.top as f32,
        crop.size.width as f32,
        crop.size.height as f32,
    ]
}

/// Тысячные доли шага чтения (нечисловое или отрицательное значение даёт 0: запись не должна ронять поток).
fn milli_of(step: f64) -> u32 {
    let milli = (step * 1000.0).round();
    if milli.is_finite() && milli >= 0.0 {
        milli.min(f64::from(u32::MAX)) as u32
    } else {
        0
    }
}

/// Матрица 3×3 по строкам в одну строку из девяти чисел.
fn flatten_rows(rows: &[[f32; 3]; 3]) -> [f32; 9] {
    let [first, second, third] = rows;
    [
        first[0], first[1], first[2], second[0], second[1], second[2], third[0], third[1], third[2],
    ]
}

/// Метка рабочего цветового пространства экрана.
fn gamut_label(gamut: DisplayGamut) -> StaticLabel {
    StaticLabel::new(match gamut {
        DisplayGamut::Srgb => "srgb",
        DisplayGamut::DisplayP3 => "display_p3",
        DisplayGamut::Rec2020 => "rec2020",
        DisplayGamut::AcesAp1 => "aces_ap1",
    })
}

/// Метка профиля выхода: кривая передачи (охват записан отдельным полем `gamut`).
fn output_profile_label(params: &IspParams) -> StaticLabel {
    StaticLabel::new(match params.output_profile.transfer() {
        OutputTransfer::Srgb => "srgb",
        OutputTransfer::HlgBt2100 => "hlg",
        OutputTransfer::PqSt2084 { .. } => "pq",
        OutputTransfer::Acescct => "acescct",
    })
}

/// Метка основы тона.
fn tone_base_label(base: &ResolvedToneBase) -> StaticLabel {
    StaticLabel::new(match base {
        ResolvedToneBase::Legacy => "legacy",
        ResolvedToneBase::Agx(_) => "agx",
        ResolvedToneBase::Aces(_) => "aces",
        ResolvedToneBase::Filmic(_) => "filmic",
    })
}

/// Набор стадий ISP в словаре журнала. Исчерпывающий `match`: новая стадия ISP не соберётся, пока её не назовут.
fn stage_set_of(stages: IspStageSet) -> ProcessingStageSet {
    stages
        .iter()
        .map(|stage| match stage {
            IspStage::Levels => ProcessingStage::Levels,
            IspStage::LensShading => ProcessingStage::LensShading,
            IspStage::WhiteBalance => ProcessingStage::WhiteBalance,
            IspStage::Demosaic => ProcessingStage::Demosaic,
            IspStage::Color => ProcessingStage::Color,
            IspStage::GamutCompression => ProcessingStage::GamutCompression,
            IspStage::Tone => ProcessingStage::Tone,
            IspStage::LookColor => ProcessingStage::LookColor,
            IspStage::LookLut => ProcessingStage::LookLut,
            IspStage::OutputGamutCompression => ProcessingStage::OutputGamutCompression,
            IspStage::Oetf => ProcessingStage::Oetf,
            IspStage::AwbStatistics => ProcessingStage::AwbStatistics,
        })
        .collect()
}

/// Метка решения о виньетировании: применена ли карта и, если нет, почему.
fn lens_shading_label(step: &LensShadingStep) -> StaticLabel {
    StaticLabel::new(match step {
        LensShadingStep::Apply(_) => "applied",
        LensShadingStep::Skip(LensShadingSkipReason::NotCalibrated) => "skipped_not_calibrated",
        LensShadingStep::Skip(LensShadingSkipReason::DisabledByControl) => "skipped_disabled",
    })
}

#[cfg(test)]
#[path = "processing_tests.rs"]
mod tests;
