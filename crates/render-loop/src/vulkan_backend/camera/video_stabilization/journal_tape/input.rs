//! Сборка записи `stab_input`: что стабилизатор получил на входе кадра и что он знал после подачи.
//!
//! Запись пишется на КАЖДЫЙ кадр, дошедший до `StabilizerCore::ingest_frame`, включая ранние выходы: кадр без
//! геометрии камеры или с негодным временем стабилизатору не подаётся, но в журнале он виден (`ingest`).
//!
//! # Что значат поля у непринятого кадра
//! Стабилизатор такому кадру `push_frame` не вызывал, поэтому отчёта о подаче (`push`) нет, а геометрии у
//! `no_geometry` нет вовсе. Схема записи не допускает пустых `push` и `geometry`, поэтому пишутся нейтральные
//! значения: `push` — «окно 0..0, отсчётов 0, поворота 0» с покрытием `no_samples`, геометрия — нули. Читать такие
//! поля нужно ТОЛЬКО при `ingest: pushed`; по `ingest` инструмент отличает «гироскоп молчал» от «кадр не подан».

use frame_journal::record::{
    StabGeometry, StabGravity, StabIngest, StabInputRecord, StabMemory, StabPushReport, StabRecordError, StabStreamKey,
    StabTiming, StabilizationRecord, TimingFallback,
};
use shell_contract::gravity::GravitySample;
use video_stabilization::{PushReport, VideoStabilizer};

use super::labels::{
    camera_state_label, coverage_label, gravity_gate_label, lens_facing_label, ois_geometry_label,
    timing_fallback_label,
};
use crate::vulkan_backend::camera::journal::stabilization::StabilizerInstance;
use crate::vulkan_backend::camera::video_stabilization::geometry_source::ResolvedGeometry;
use crate::vulkan_backend::camera::video_stabilization::{IngestEpoch, StabilizerFrameMeta};

/// Откуда взяты выдержка и перекос затвора в записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vulkan_backend::camera::video_stabilization) enum TimingSource {
    /// После подстановки из памяти потока: поле `fallback` говорит, что в паспорте кадра не нашлось.
    ResolvedFromStreamMemory,
    /// Значения паспорта как есть (память потока не трогалась, подстановки не было): `fallback: none`.
    PassportOnly,
}

/// Всё, из чего собирается `stab_input` одного кадра. Данные берутся у владельцев (паспорт кадра, стабилизатор),
/// второго расчёта ради журнала нет.
pub(in crate::vulkan_backend::camera::video_stabilization) struct InputFacts<'a> {
    pub ingest: StabIngest,
    pub frame_id: u64,
    pub meta: &'a StabilizerFrameMeta,
    /// Эпоха потока на приёме: она же стоит в ключе потока стабилизатора.
    pub epoch: IngestEpoch,
    /// Выдержка и перекос ПОСЛЕ подстановки из памяти потока (или сырые значения паспорта у `no_geometry`).
    pub exposure_ns: i64,
    pub readout_skew_ns: i64,
    pub timing_source: TimingSource,
    /// Геометрия камеры; `None` — у кадра её нет (`no_geometry`).
    pub geometry: Option<&'a ResolvedGeometry>,
    /// Размер выходного кадра, как он передан стабилизатору.
    pub output_extent: [u32; 2],
    /// Показание гравитации ровно в том виде, как оно передано `push_frame`.
    pub gravity: Option<GravitySample>,
    /// Отчёт о подаче; `None` — кадр стабилизатору не подавался.
    pub push: Option<PushReport>,
    /// Стабилизатор после вызова: из него берётся долгая память.
    pub stabilizer: &'a VideoStabilizer,
}

/// Собирает запись. Ошибка — запись не собрана (слишком длинный идентификатор камеры); приёмник считает её потерей.
pub(super) fn build_input_record(
    instance: StabilizerInstance,
    gyro_high_water_ns: Option<i64>,
    facts: &InputFacts<'_>,
) -> Result<StabilizationRecord, StabRecordError> {
    let meta = facts.meta;
    let memory_words = facts.stabilizer.long_memory().to_words();
    let sensor_ns = meta.sensor_timestamp.as_nanos();
    Ok(StabilizationRecord::StabInput(StabInputRecord {
        instance: instance.number(),
        frame_id: facts.frame_id,
        seq: meta.sequence.0,
        sensor_ns,
        ingest: facts.ingest,
        stream: StabStreamKey::new(meta.camera.as_str(), facts.epoch.0)?,
        timing: StabTiming {
            exposure_start_ns: sensor_ns,
            exposure_ns: facts.exposure_ns,
            readout_skew_ns: facts.readout_skew_ns,
            rows: meta.valid_area.size.height.max(1),
            fallback: match facts.timing_source {
                TimingSource::ResolvedFromStreamMemory => {
                    timing_fallback_label(meta.exposure.is_none(), meta.readout_skew.is_none())
                }
                TimingSource::PassportOnly => TimingFallback::None,
            },
        },
        geometry: facts.geometry.map(geometry_record),
        valid_area: rect_array(meta.valid_area),
        output_extent: facts.output_extent,
        user_zoom_crop: Some(rect_array(meta.screen_crop_rect)),
        // Ровно то, что ушло в `set_active_source_rect`: плана кадра нет (`None`) — поля нет.
        source_rect: meta.plan_source_crop.map(rect_array),
        lens_facing: Some(lens_facing_label(meta.lens_facing)),
        gravity: facts.gravity.map(|sample| StabGravity {
            t_ns: sample.time.as_nanos(),
            x: sample.vector.x,
            y: sample.vector.y,
            z: sample.vector.z,
        }),
        gyro_hwm_ns: gyro_high_water_ns,
        push: facts.push.map(push_record),
        camera: camera_state_label(meta.lens_echo),
        memory: StabMemory::new(memory_words.layout_version, &memory_words.words)?,
    }))
}

/// Прямоугольник пикселей как `[x, y, w, h]`.
pub(super) fn rect_array(rect: camera_contract::geometry::PixelRect) -> [u32; 4] {
    [rect.left, rect.top, rect.size.width, rect.size.height]
}

/// Геометрия камеры в виде записи.
fn geometry_record(resolved: &ResolvedGeometry) -> StabGeometry {
    let geometry = &resolved.geometry;
    let axes = geometry.gyro_axes().matrix();
    let principal = geometry.principal_point();
    StabGeometry {
        focal_px: geometry.focal_px(),
        principal: [principal.x, principal.y],
        // Матрица «оси гироскопа → оси камеры» по строкам.
        gyro_axes: std::array::from_fn(|index| axes[index / 3][index % 3]),
        ois: ois_geometry_label(geometry.stabilization()),
        clock_offset_ns: geometry.clock_offset().as_nanos(),
        // Откуда взята геометрия: профиль или придумана (пункт 8 sim-04d).
        source: Some(resolved.source.journal_label()),
    }
}

/// Отчёт стабилизатора о подаче в виде записи.
fn push_record(report: PushReport) -> StabPushReport {
    let (coverage, gap) = coverage_label(report.coverage);
    StabPushReport {
        coverage,
        gap_from_ns: gap.map(|(from_ns, _)| from_ns),
        gap_to_ns: gap.map(|(_, to_ns)| to_ns),
        window_from_ns: report.window_from_ns,
        window_to_ns: report.window_to_ns,
        samples: report.gyro_window.samples,
        first_ns: report.gyro_window.first_ns,
        last_ns: report.gyro_window.last_ns,
        max_spacing_ns: report.gyro_window.max_spacing_ns,
        step_rotation: report.step_rotation_rad(),
        step_dt_ns: report.step_dt_ns,
        gravity_gate: gravity_gate_label(report.gravity),
        gravity_age_ns: report.gravity_age_ns,
    }
}
