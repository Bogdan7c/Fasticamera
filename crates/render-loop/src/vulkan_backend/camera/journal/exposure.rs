//! Записи слоёв `exposure` и `white` потока рендера (flight-recorder 05): `ae_frame`, `ae_metering`, плитки статистики
//! `ae_tiles` и `white_frame`, а также действие основы `metering_period`.
//!
//! # Кто чем владеет
//! * факты рождают владельцы состояния: `ExposureRunner` ([`AeFrameFacts`], исходы замеров через [`MeteringObserver`]),
//!   `WhiteBalanceRunner` ([`WhiteFrameFacts`]), расписание статистики (`StatisticsDecision`) и сессия (какой кадр);
//! * здесь факты ПЕРЕВОДЯТСЯ в словарь журнала (`frame-journal` словаря рендера не знает) и отдаются приёмнику;
//! * ключ кадра — пара `seq` + `sensor_ns` (E2). У `ae_metering` это ИЗМЕРЕННЫЙ кадр (ответ запаздывает на несколько
//!   кадров), у остальных — кадр обработки.
//!
//! # Инварианты
//! 1. Журнал только наблюдает (E10): ни один метод не возвращает значения для решений конвейера.
//! 2. Выключенный слой — пустышка (E13): факты читаются ВНУТРИ замыкания отдачи, которое приёмник вызывает, только если
//!    слой включён; кучи на горячем пути нет (плитки копируются в общий черновик сводок, `summary_scratch`).
//! 3. `white_frame.applied_xy` — та же цветность, что ушла в параметры ISP кадра: её передаёт сессия из плана белой, а не
//!    пересчитывает журнал (E21).
//! 4. `ae_metering.area.rect` не пишется: у замера есть только номер тапа, а регион знает указание на кадре
//!    (`ae_frame.area.rect`); связь — по номеру тапа.

use std::num::NonZeroU32;

use camera_contract::auto_exposure::{
    ExposureAuthority, ExposureProposal, ExposureTrackingPause, MeasurementQuality, MeteredArea, ProposalConvergence,
};
use camera_contract::geometry::PixelSize;
use camera_contract::three_a::{AeAfLock, MeteringRegion, PointOfInterest};
use frame_journal::record::{
    ActionRecord, AeArea, AeAuthority, AeConvergence, AeFrameRecord, AeMeasurement, AeMeteringRecord,
    AeMeteringVerdict, AeProposalNote, AeQuality, AeStats, AeTracking, EventRecord, ExposureRecord, LockState,
    StaticLabel, StatsReason, StatsVerdict, WhiteAppliedFrom, WhiteChromaticityRecord, WhiteFrameRecord,
    WhitePointRecord, WhiteRamp, WhiteRecord, WhiteReveal,
};
use frame_journal::{
    JournalLayer, JournalSummaryGrid, ShaderSummaryRecord, SummaryExtent, SummaryFrameKey, SummaryGridSide,
    SummaryShape, SummaryUnit,
};
use isp_model::color::chromaticity::Chromaticity;
use isp_model::statistics::AwbStatistics;
use scene_estimation::exposure::ExposureMeasurement;

use super::RenderJournal;
use super::summary_failure::{SummaryFailure, SummaryStage};
use crate::viewfinder::AwbFrameIdentity;
use crate::vulkan_backend::camera::exposure::{
    AeFrameFacts, MeasurementFailure, MeteringNote, MeteringObserver, MeteringVerdict,
};
use crate::vulkan_backend::camera::statistics_schedule::{StatisticsDecision, StatisticsReason, StatisticsVerdict};
use crate::vulkan_backend::camera::white_balance::{ColdStartNote, WhiteFrameFacts};

/// Стадия сводки плиток статистики автоматики (слой `exposure`).
const AE_TILES_STAGE: &str = "ae_tiles";
/// Вариант: плитки читает CPU целиком и пишет как есть (не по зонам шейдера).
const AE_TILES_VARIANT: &str = "awb_tiles";
/// Поля плитки в порядке `AwbTile` (`sum_*` — суммы квантованных отсчётов, `*_cells` — числа ячеек).
const AE_TILES_FIELD_NAMES: &[&str] = &["sum_r", "sum_g", "sum_b", "used_cells", "saturated_cells"];

impl RenderJournal {
    /// Запись `ae_frame` кадра `frame`: решение AE на кадре обработки. `decision` — решение расписания статистики ЭТОГО
    /// кадра, `facts` — факты runner (читаются, только если слой включён).
    pub(in crate::vulkan_backend::camera) fn note_ae_frame(
        &self,
        frame: AwbFrameIdentity,
        decision: StatisticsDecision,
        facts: impl FnOnce() -> AeFrameFacts,
    ) {
        self.sink
            .emit_exposure(|| Ok(ExposureRecord::AeFrame(ae_frame_record(frame, decision, &facts()))));
    }

    /// Запись `white_frame` кадра `frame`. `applied_xy` — цветность, ушедшая в параметры ISP этого кадра.
    pub(in crate::vulkan_backend::camera) fn note_white_frame(
        &self,
        frame: AwbFrameIdentity,
        applied_xy: Chromaticity,
        facts: impl FnOnce() -> WhiteFrameFacts,
    ) {
        self.sink
            .emit_white(|| Ok(WhiteRecord::WhiteFrame(white_frame_record(frame, applied_xy, &facts()))));
    }

    /// Действие основы `metering_period`: частота замера реально сменилась на `period` кадров.
    pub(in crate::vulkan_backend::camera) fn note_metering_period_applied(&self, period: NonZeroU32) {
        self.action(ActionRecord::MeteringPeriod { frames: period.get() });
    }

    /// Наблюдатель замеров, пишущий в этот журнал (его отдают runner'у AE на время приёма статистики слота).
    pub(in crate::vulkan_backend::camera) fn metering_observer(&self) -> JournalMeteringObserver<'_> {
        JournalMeteringObserver { journal: self }
    }

    /// Плитки статистики автоматики кадра `frame`, прочитанные из слота `slot`, «как есть»: сетка автоматики, единица —
    /// ячейка, группа 1×1, `cell_extent` — размер изображения ячеек, над которым считались плитки (по нему ПК-инструмент
    /// восстанавливает те же прямоугольники зон, что и шейдер: формула плитки совпадает с формулой зон при группе 1).
    /// Слой выключен — ничего не делается; сетка больше предела журнала — один раз за взвод событие недоступности.
    ///
    /// `slot` — слот РЕСУРСОВ ISP, в котором считалась статистика, а не слот кольца шагов видео (`video_step.slot`,
    /// `video_tail.slot`): у кадра видоискателя шага нет вовсе. Связь записи с остальными — только по `seq` + `sensor_ns`.
    pub(in crate::vulkan_backend::camera) fn emit_ae_tiles(
        &mut self,
        frame: AwbFrameIdentity,
        slot: usize,
        cell_extent: PixelSize,
        statistics: &AwbStatistics,
    ) {
        if !self.sink.is_layer_active(JournalLayer::Exposure) {
            return;
        }
        let grid = statistics.grid();
        let (Ok(columns), Ok(rows)) = (SummaryGridSide::new(grid.columns), SummaryGridSide::new(grid.rows)) else {
            // Сетка автоматики из конфига не влезает в запись журнала: молча терять каждый кадр нельзя.
            self.note_summary_unavailable(SummaryStage::AeTiles, SummaryFailure::UnsupportedConfig);
            return;
        };
        let key = SummaryFrameKey {
            seq: frame.sequence,
            sensor_ns: frame.sensor_timestamp_nanos,
            slot: u32::try_from(slot).unwrap_or(u32::MAX),
        };
        let shape = SummaryShape {
            stage: StaticLabel::new(AE_TILES_STAGE),
            variant: StaticLabel::new(AE_TILES_VARIANT),
            unit: SummaryUnit::Cell,
            field_names: AE_TILES_FIELD_NAMES,
            grid: JournalSummaryGrid::new(columns, rows),
            extent: SummaryExtent {
                width: cell_extent.width,
                height: cell_extent.height,
            },
            group: SummaryExtent { width: 1, height: 1 },
        };
        // Журнал и черновик — разные поля: замыкание держит `&mut` на черновик, пока приёмник читает из `self.sink`.
        let scratch = &mut self.summary_scratch;
        self.sink.emit_shader_summary(JournalLayer::Exposure, || {
            let words = scratch.pack_tiles(statistics.tiles())?;
            ShaderSummaryRecord::new(key, shape, words)
        });
    }
}

/// Наблюдатель замеров AE, отдающий исходы журналу: запись `ae_metering` на каждый исход и событие
/// `ae_measurement_failed` на отказ исполнителя замера.
pub(in crate::vulkan_backend::camera) struct JournalMeteringObserver<'a> {
    journal: &'a RenderJournal,
}

impl MeteringObserver for JournalMeteringObserver<'_> {
    fn note_metering(&mut self, note: MeteringNote) {
        // Отказ исполнителя — сбой, он пишется в основу независимо от слоя (E12).
        if note.verdict == MeteringVerdict::Failed {
            self.journal.event(EventRecord::AeMeasurementFailed {
                seq: Some(note.frame.sequence),
                sensor_ns: Some(note.frame.sensor_timestamp_nanos),
                reason: StaticLabel::new(failure_label(note.failure)),
            });
        }
        self.journal.sink.emit_exposure(|| {
            Ok(ExposureRecord::AeMetering(AeMeteringRecord {
                seq: note.frame.sequence,
                sensor_ns: note.frame.sensor_timestamp_nanos,
                area: area_of_metered(note.area, None),
                verdict: metering_verdict(note.verdict),
                measurement: note.measurement.as_ref().map(measurement_record),
            }))
        });
    }
}

// ---- перевод фактов в записи ----

fn ae_frame_record(frame: AwbFrameIdentity, decision: StatisticsDecision, facts: &AeFrameFacts) -> AeFrameRecord {
    AeFrameRecord {
        seq: frame.sequence,
        sensor_ns: frame.sensor_timestamp_nanos,
        stats: AeStats {
            period: decision.period.get(),
            verdict: stats_verdict(decision.verdict),
        },
        authority: authority(facts.authority),
        tracking: tracking(facts.tracking),
        area: area_of_point(facts.metering, facts.buffer_size),
        lock: lock_state(facts.lock),
        bias_ev: facts.bias_ev,
        target_log2_s_iso: facts.target_log2_seconds_iso,
        convergence: facts.convergence.map(convergence),
        quality: facts.quality.map(quality),
        display_gain_ev: facts.display_gain_ev,
        directive_generation: facts.directive_generation,
        proposal: facts.proposal_published.as_ref().map(proposal_note),
    }
}

fn white_frame_record(frame: AwbFrameIdentity, applied_xy: Chromaticity, facts: &WhiteFrameFacts) -> WhiteFrameRecord {
    let point = |point: crate::vulkan_backend::camera::white_balance::applied::WhitePoint| WhitePointRecord {
        mired: point.mired,
        duv: point.duv,
    };
    WhiteFrameRecord {
        seq: frame.sequence,
        sensor_ns: frame.sensor_timestamp_nanos,
        applied: facts.applied.map(point),
        applied_xy: WhiteChromaticityRecord {
            x: applied_xy.x,
            y: applied_xy.y,
        },
        applied_from: if facts.applied.is_some() {
            WhiteAppliedFrom::Directive
        } else {
            WhiteAppliedFrom::NoDirective
        },
        target: facts.target.map(point),
        transition: facts
            .ramp_progress
            .map_or(WhiteRamp::None, |progress| WhiteRamp::Ramping { progress }),
        directive_generation: facts.directive_generation,
        request: facts.request,
        cold_start: facts.cold_start.map(|note| match note {
            ColdStartNote::Show => WhiteReveal::Show,
            ColdStartNote::Hide => WhiteReveal::Hide,
            ColdStartNote::ShowForced { hidden } => WhiteReveal::ShowForced { hidden },
        }),
    }
}

fn stats_verdict(verdict: StatisticsVerdict) -> StatsVerdict {
    match verdict {
        StatisticsVerdict::Computed(reason) => StatsVerdict::Computed {
            reason: match reason {
                StatisticsReason::Periodic => StatsReason::Periodic,
                StatisticsReason::ColdStart => StatsReason::ColdStart,
                StatisticsReason::ColdStartCover => StatsReason::ColdStartCover,
                StatisticsReason::StreamStart => StatsReason::StreamStart,
                StatisticsReason::Preflash => StatsReason::Preflash,
                StatisticsReason::AfterPreflash => StatsReason::AfterPreflash,
            },
        },
        StatisticsVerdict::SkippedByPeriod => StatsVerdict::SkippedByPeriod,
        StatisticsVerdict::NotNeeded => StatsVerdict::NotNeeded,
    }
}

fn authority(authority: ExposureAuthority) -> AeAuthority {
    match authority {
        ExposureAuthority::Automatic => AeAuthority::Automatic,
        ExposureAuthority::SemiAutomatic => AeAuthority::SemiAutomatic,
        ExposureAuthority::Manual => AeAuthority::Manual,
    }
}

fn tracking(pause: ExposureTrackingPause) -> AeTracking {
    match pause {
        ExposureTrackingPause::Running => AeTracking::Running,
        ExposureTrackingPause::Paused => AeTracking::Paused,
    }
}

fn lock_state(lock: AeAfLock) -> LockState {
    match lock {
        AeAfLock::Unlocked => LockState::Unlocked,
        AeAfLock::Locked => LockState::Locked,
    }
}

fn convergence(convergence: ProposalConvergence) -> AeConvergence {
    match convergence {
        ProposalConvergence::Searching => AeConvergence::Searching,
        ProposalConvergence::Settled => AeConvergence::Settled,
        ProposalConvergence::Holding => AeConvergence::Holding,
    }
}

fn quality(quality: MeasurementQuality) -> AeQuality {
    match quality {
        MeasurementQuality::Measured => AeQuality::Measured,
        MeasurementQuality::ClippedHighlights => AeQuality::ClippedHighlights,
        MeasurementQuality::TooDark => AeQuality::TooDark,
    }
}

fn proposal_note(proposal: &ExposureProposal) -> AeProposalNote {
    AeProposalNote {
        measured_sensor_ns: proposal.measured_frame.as_nanos(),
        target_log2_s_iso: proposal.target.seconds_iso().log2(),
        convergence: convergence(proposal.convergence),
        quality: quality(proposal.quality),
        area: area_of_metered(proposal.metered_area, None),
    }
}

/// Область замера по номеру тапа (региона нет — только если вызывающий его не знает).
fn area_of_metered(area: MeteredArea, rect: Option<[f32; 4]>) -> AeArea {
    match area {
        MeteredArea::WholeFrame => AeArea::WholeFrame,
        MeteredArea::Point(request) => AeArea::Point {
            request: request.0,
            rect,
        },
    }
}

/// Область по указанию движка: у точки есть регион, его прямоугольник считается по размеру буфера потока.
fn area_of_point(point: PointOfInterest, frame: Option<PixelSize>) -> AeArea {
    match point {
        PointOfInterest::WholeFrame => AeArea::WholeFrame,
        PointOfInterest::Point { region, request } => AeArea::Point {
            request: request.0,
            rect: Some(region_rect(region, frame)),
        },
    }
}

/// Область точки `[x, y, ширина, высота]` в долях кадра, обрезанная по границе кадра: центр тапа остаётся центром,
/// сторона квадрата — доля МЕНЬШЕЙ стороны кадра (так режет регион бэкенд камеры). Размер кадра неизвестен — кадр
/// считается квадратным.
///
/// Та же формула, что у записи действия `metering_point` в движке камеры (`camera-core`, `engine/journal/actions.rs`):
/// у неё нет общего владельца в контракте, поэтому здесь её копия, закреплённая тестом.
pub(in crate::vulkan_backend::camera) fn region_rect(region: MeteringRegion, frame: Option<PixelSize>) -> [f32; 4] {
    let (width, height) = frame.map_or((1.0_f32, 1.0_f32), |size| (size.width as f32, size.height as f32));
    let shorter = width.min(height).max(1.0);
    let half_width = region.size_fraction() * shorter / width.max(1.0) / 2.0;
    let half_height = region.size_fraction() * shorter / height.max(1.0) / 2.0;
    let (center_x, center_y) = (region.center().x(), region.center().y());
    let left = (center_x - half_width).max(0.0);
    let top = (center_y - half_height).max(0.0);
    let right = (center_x + half_width).min(1.0);
    let bottom = (center_y + half_height).min(1.0);
    [left, top, right - left, bottom - top]
}

fn metering_verdict(verdict: MeteringVerdict) -> AeMeteringVerdict {
    match verdict {
        MeteringVerdict::Accepted => AeMeteringVerdict::Accepted,
        MeteringVerdict::Failed => AeMeteringVerdict::Failed,
        MeteringVerdict::RejectedForeignArea => AeMeteringVerdict::RejectedForeignArea,
        MeteringVerdict::RejectedStale => AeMeteringVerdict::RejectedStale,
        MeteringVerdict::IgnoredManual => AeMeteringVerdict::IgnoredManual,
        MeteringVerdict::IgnoredHolding => AeMeteringVerdict::IgnoredHolding,
        MeteringVerdict::SkippedNoPairedExposure => AeMeteringVerdict::SkippedNoPairedExposure,
        MeteringVerdict::SkippedNoExposureStamp => AeMeteringVerdict::SkippedNoExposureStamp,
        MeteringVerdict::SkippedMeterBusy => AeMeteringVerdict::SkippedMeterBusy,
        MeteringVerdict::SkippedAreaUnavailable => AeMeteringVerdict::SkippedAreaUnavailable,
        MeteringVerdict::StatisticsStale => AeMeteringVerdict::StatisticsStale,
    }
}

fn measurement_record(measurement: &ExposureMeasurement) -> AeMeasurement {
    AeMeasurement {
        required_log2_s_iso: measurement.required_product.seconds_iso().log2(),
        quality: quality(measurement.quality),
        scene_log2_luminance: measurement.scene_log2_luminance,
        clipped_fraction: measurement.clipped_fraction,
        dark_fraction: measurement.dark_fraction,
        used_weight: measurement.used_weight,
        protection_ev: measurement.protection_ev,
        mean_luminance: measurement.mean_luminance,
        mean_green_level: measurement.mean_green_level,
    }
}

/// Метка причины отказа исполнителя замера (словарь исполнителя журналу неизвестен).
fn failure_label(failure: Option<MeasurementFailure>) -> &'static str {
    match failure {
        Some(MeasurementFailure::InvalidConfig) => "invalid_config",
        Some(MeasurementFailure::GridMismatch) => "grid_mismatch",
        Some(MeasurementFailure::NoUsableTiles) => "no_usable_tiles",
        Some(MeasurementFailure::ProductOutOfRange) => "product_out_of_range",
        None => "unknown",
    }
}

#[cfg(test)]
#[path = "exposure_tests.rs"]
mod tests;
