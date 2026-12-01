//! Стороны в работе над кадром (`frame_job::run_frame`): подготовка сторон пути, факты кадра стадиям, запись
//! сторон в командный буфер и сбор после кадра. Вынесено из `frame_job`, чтобы правило «какая сторона на каком пути»
//! жило в одном месте.
//!
//! # Пути
//! * Качественный: каждая нужная сторона — цепочка V4 (продукт без шва, наборы со своими стадиями).
//! * Видоискатель: продукт — слитый проход; наборы — передний проход → стадии → видоискатель из плоскости.
//!
//! # Факты кадра стадиям
//! Собираются один раз на кадр (модель шума, движение под объединённый спрос сторон) и подаются всем нужным сторонам
//! пути ДО записи кадра. Движение считается только если его попросила хоть одна включённая стадия, объявившая вход
//! «движение камеры».

use ash::vk;
use gpu_vulkan::raw_mosaic_preview::MosaicSource;
use isp_model::params::IspParams;
use isp_vulkan::quality::VideoFrameInput;
use lab_stages::StageRegistry;

use super::alignment::tracker::CurrentFrame;
use super::api::{IspPath, SideSource, SideTiming, TimingCoverage};
use super::frame_job::{FrameJobError, OpenSeries};
use super::sides::Sides;
use crate::gpu::plane_viewfinder_side::PlaneSideFrame;
use gpu_vulkan::context::GpuContext;

/// Метка прохода видоискателя из плоскости в отчёте времени стороны.
const PLANE_VIEWFINDER_PASS: &str = "viewfinder_from_plane";
/// Метка слитого прохода видоискателя.
const FUSED_VIEWFINDER_PASS: &str = "viewfinder_fused";

/// Готовит стороны пути к кадру `index`: правило памяти (продолжается только после `index − 1`) и создание сторон
/// при первой нужде.
pub(crate) fn prepare_sides(
    context: &GpuContext,
    registry: &StageRegistry,
    sides: &mut Sides,
    index: u64,
    reset_memory: bool,
    needed: &[SideSource],
    path: IspPath,
) -> Result<(), FrameJobError> {
    for side in needed {
        sides.prepare_for_frame(path, *side, index, reset_memory);
        match (path, side) {
            (IspPath::Quality, _) => {
                sides.quality(context, *side, registry)?;
            }
            (IspPath::Viewfinder, SideSource::Product) => {
                sides.viewfinder(context)?;
            }
            (IspPath::Viewfinder, _) => {
                sides.plane_viewfinder(context, *side, registry)?;
            }
        }
    }
    Ok(())
}

/// Собирает факты кадра и подаёт их стадиям нужных сторон пути (до записи кадра).
pub(crate) fn feed_stage_facts(
    series: &mut OpenSeries,
    frame: &CurrentFrame<'_>,
    needed: &[SideSource],
    path: IspPath,
) {
    let demands = series.sides.motion_demands(path, needed);
    let facts = series.stage_facts.facts_for(frame, demands);
    series.sides.prepare_stage_frame(path, needed, &facts.borrowed());
}

/// Всё, что нужно сторонам для записи кадра.
pub(crate) struct SideFrame<'a> {
    /// Вход цепочки V4 (качественный путь).
    pub quality: &'a VideoFrameInput<'a>,
    /// Кадр камеры.
    pub source: &'a MosaicSource,
    /// Параметры кадра текущего пути.
    pub params: &'a IspParams,
}

/// Записывает нужные стороны пути в командный буфер.
pub(crate) fn record_sides(
    sides: &mut Sides,
    command_buffer: vk::CommandBuffer,
    needed: &[SideSource],
    path: IspPath,
    frame: &SideFrame<'_>,
) -> Result<(), FrameJobError> {
    for side in needed {
        match (path, side) {
            (IspPath::Quality, _) => {
                if let Some(quality) = sides.existing_quality_mut(*side) {
                    quality.record(command_buffer, frame.quality)?;
                }
            }
            (IspPath::Viewfinder, SideSource::Product) => {
                if let Some(viewfinder) = sides.existing_viewfinder_mut() {
                    viewfinder.record(command_buffer, frame.source, frame.params, frame.quality.valid_area)?;
                }
            }
            (IspPath::Viewfinder, _) => {
                if let Some(plane) = sides.existing_plane_viewfinder_mut(*side) {
                    plane.record(
                        command_buffer,
                        &PlaneSideFrame {
                            source: frame.source,
                            params: frame.params,
                            valid_area: frame.quality.valid_area,
                            stream: frame.quality.stream,
                            sequence: frame.quality.sequence,
                        },
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Сабмит с кадром принят очередью: приёмникам качественных сторон это нужно знать (контракт приёмника).
pub(crate) fn after_submit(sides: &mut Sides, needed: &[SideSource], path: IspPath) -> Result<(), FrameJobError> {
    if path == IspPath::Quality {
        for side in needed {
            if let Some(quality) = sides.existing_quality_mut(*side) {
                quality.after_submit()?;
            }
        }
    }
    Ok(())
}

/// Fence кадра сигнален: освобождает слоты сторон, отмечает кадр обработанным и отдаёт время сторон.
pub(crate) fn collect_sides(
    sides: &mut Sides,
    needed: &[SideSource],
    path: IspPath,
    index: u64,
) -> Result<Vec<SideTiming>, FrameJobError> {
    let mut timings = Vec::new();
    for side in needed {
        let collected = match (path, side) {
            (IspPath::Quality, _) => match sides.existing_quality_mut(*side) {
                Some(quality) => quality
                    .collect()?
                    .map(|collected| super::frame_job::side_timing(*side, &collected)),
                None => None,
            },
            (IspPath::Viewfinder, SideSource::Product) => match sides.existing_viewfinder_mut() {
                Some(viewfinder) => viewfinder.collect()?.map(|total_ms| {
                    single_pass_timing(*side, FUSED_VIEWFINDER_PASS, total_ms, TimingCoverage::WholeSide)
                }),
                None => None,
            },
            (IspPath::Viewfinder, _) => match sides.existing_plane_viewfinder_mut(*side) {
                Some(plane) => plane.collect()?.map(|total_ms| {
                    single_pass_timing(
                        *side,
                        PLANE_VIEWFINDER_PASS,
                        total_ms,
                        TimingCoverage::PlaneViewfinderPassOnly,
                    )
                }),
                None => None,
            },
        };
        timings.extend(collected);
        sides.note_processed(path, *side, index);
    }
    Ok(timings)
}

/// Время стороны из одного прохода.
fn single_pass_timing(source: SideSource, pass: &str, total_ms: f64, coverage: TimingCoverage) -> SideTiming {
    SideTiming {
        source,
        passes: vec![(pass.to_owned(), total_ms)],
        total_ms,
        coverage,
    }
}
