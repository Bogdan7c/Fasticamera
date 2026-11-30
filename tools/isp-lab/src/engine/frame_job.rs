//! Работа над одним кадром серии: чтение → загрузка на GPU → стороны сравнения → (сборка картинки окна) →
//! отправка → ожидание → время проходов и картинка.
//!
//! Всё на GPU — один командный буфер: стороны пишут свои картинки, сборка окна читает их в том же буфере
//! (приёмники отдают картинки на чтение compute при записи команд). Стенд ждёт кадр, прежде чем брать следующий:
//! один слот кадра у каждой стороны.

use std::time::Duration;

use gpu_vulkan::context::GpuContext;
use gpu_vulkan::error::GpuError;
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::one_shot_queue::{CompletedWork, DrainOutcome, OneShotSubmitter, SubmitError, WorkFailure, WorkStatus};
use gpu_vulkan::saturation::{HostRawFrame, RawFrameError};
use isp_model::cfa::RgbChannel;
use isp_vulkan::quality::{HeadroomTimings, StreamGeneration, VideoFrameInput};
use isp_vulkan::viewfinder::ViewfinderError;
use lab_stages::StageRegistry;
use raw_series::reader::{RecordedFrame, RecordedRegion};

use super::alignment::setup::LoadedMotionProfile;
#[cfg(test)]
use super::alignment::setup::MOTION_PROFILE_NOT_CONFIGURED;
use super::alignment::stage::AlignmentStage;
use super::alignment::tracker::CurrentFrame;
use super::api::{Comparison, FrameReport, IspPath, ProbeReport, ScopesTarget, SideSource, SideTiming};
use super::sides::Sides;
use crate::frame_params::{NeutralTracker, ParamsError, SeriesIsp};
use crate::gpu::alignment_view::AlignmentViewError;
use crate::gpu::compose::{ComposeError, ComposeRequest, ComposeSource, ComposedFrame, Composer};
use crate::gpu::quality_side::SideError;
use crate::gpu::stand_scopes::{ScopePictures, StandScopes, StandScopesError};
use crate::raw10::raw10_code;
use crate::removed_gain::RemovedGain;
use crate::series_source::{SeriesSource, SourceError};
use crate::view::{ComparisonLayout, PixelExtent, Placement, Side, ViewTransform};

/// Ошибка работы над кадром (текстом уходит в строку ошибки окна).
#[derive(Debug, thiserror::Error)]
pub(crate) enum FrameJobError {
    /// Кадр не прочитался.
    #[error(transparent)]
    Source(#[from] SourceError),
    /// Параметры ISP не собрались.
    #[error(transparent)]
    Params(#[from] ParamsError),
    /// В кадре нет нужной области.
    #[error("в кадре нет области `{0}`")]
    MissingRegion(String),
    /// Кадр не загрузился на GPU.
    #[error("загрузка кадра: {0}")]
    Upload(#[from] RawFrameError),
    /// Сторона качественного пути отказала.
    #[error(transparent)]
    Side(#[from] SideError),
    /// Видоискатель отказал.
    #[error("видоискатель: {0}")]
    Viewfinder(#[from] ViewfinderError),
    /// Приборы продукта отказали.
    #[error(transparent)]
    Scopes(#[from] StandScopesError),
    /// Вид «Совмещение» отказал на GPU.
    #[error(transparent)]
    Alignment(#[from] AlignmentViewError),
    /// Сборка картинки окна отказала.
    #[error("картинка окна: {0}")]
    Compose(#[from] ComposeError),
    /// GPU: отправка, ожидание, опрос.
    #[error("GPU: {0}")]
    Gpu(#[from] GpuError),
    /// Все слоты очереди отправок заняты работой, чьё завершение не наблюдено (дефект порядка вызовов движка).
    #[error("очередь отправок занята: все {capacity} слотов в полёте")]
    QueueFull {
        /// Ёмкость очереди.
        capacity: usize,
    },
    /// Очередь не может ответить за работу (чужой токен или слот потерян после ошибки GPU): исход неизвестен.
    #[error("исход отправки неизвестен: {0}")]
    WorkLost(&'static str),
    /// GPU не закончил кадр за отведённое время.
    #[error("GPU не закончил кадр за {0:?}")]
    TimedOut(Duration),
}

/// Что окно видит и как: путь, сравнение, вид, размер области кадра, курсор, номер картинки.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ComposePlan {
    /// Путь ISP.
    pub path: IspPath,
    /// Сравнение.
    pub comparison: Comparison,
    /// Вид.
    pub view: ViewTransform,
    /// Размер области кадра в окне.
    pub viewport: PixelExtent,
    /// Пиксель окна под курсором.
    pub probe: Option<[u32; 2]>,
    /// Номер новой картинки.
    pub generation: u64,
    /// Усиление вида «что убрано».
    pub removed_gain: RemovedGain,
    /// По какой стороне считать приборы продукта.
    pub scopes: ScopesTarget,
}

/// Объекты GPU движка, общие для всех кадров.
pub(crate) struct GpuKit {
    /// Контекст.
    pub context: GpuContext,
    /// Очередь разовых отправок (один кадр в полёте).
    pub submitter: OneShotSubmitter,
    /// Сборка картинки окна.
    pub composer: Composer,
    /// Приборы продукта (гистограмма и waveform).
    pub scopes: StandScopes,
    /// Реестр стадий.
    pub registry: StageRegistry,
    /// Сколько ждать кадр.
    pub wait: Duration,
}

/// Открытая серия со всем, что к ней относится.
pub(crate) struct OpenSeries {
    /// Кадры.
    pub source: SeriesSource,
    /// Параметры ISP.
    pub isp: SeriesIsp,
    /// Белое кадров.
    pub neutral: NeutralTracker,
    /// Стороны сравнения.
    pub sides: Sides,
    /// Поколение потока стенда (меняется при открытии серии: память стадий другой серии чужая).
    pub stream: StreamGeneration,
    /// Последний показанный кадр (для значения RAW под курсором и пересборки без нового кадра).
    pub shown: Option<ShownFrame>,
    /// Вид «Совмещение»: память прошлого кадра и картинка (работает только пока вид показан).
    pub alignment: AlignmentStage,
}

impl OpenSeries {
    /// Открывает серию без профиля движения (вид «Совмещение» скажет, что профиля нет): ядро и тесты видов, которым
    /// совмещение не нужно.
    #[cfg(test)]
    pub(crate) fn open(
        directory: &std::path::Path,
        settings: [lab_stages::SettingsSet; 2],
        stream: StreamGeneration,
    ) -> Result<(Self, super::api::SeriesSummary), String> {
        Self::open_with_motion(
            directory,
            settings,
            stream,
            &Err(MOTION_PROFILE_NOT_CONFIGURED.to_owned()),
        )
    }

    /// То же, что [`Self::open`], с профилем движения устройства для вида «Совмещение».
    pub(crate) fn open_with_motion(
        directory: &std::path::Path,
        settings: [lab_stages::SettingsSet; 2],
        stream: StreamGeneration,
        motion_profile: &LoadedMotionProfile,
    ) -> Result<(Self, super::api::SeriesSummary), String> {
        let source = SeriesSource::open(directory).map_err(|error| error.to_string())?;
        let isp = SeriesIsp::from_manifest(source.manifest()).map_err(|error| error.to_string())?;
        let fallback = isp.fallback_neutral().map_err(|error| error.to_string())?;
        let manifest = source.manifest();
        let output = isp.layout().output_extent();
        let summary = super::api::SeriesSummary {
            id: manifest.series_id.0.clone(),
            camera: manifest.stream.camera.to_string(),
            frame: output,
            frames_written: source.frame_count(),
            frames_skipped: manifest.counters.skipped_total(),
            capture_fps: f64::from(manifest.stream.frame_rate.frames_per_second()),
            outcome: crate::catalog::outcome_label(&manifest.outcome),
            is_crop: isp.shading() == crate::frame_params::ShadingPolicy::OffForCrop,
            upright_rotation: crate::view::Rotation::upright_for(manifest.stream.sensor_orientation),
        };
        let extent = ash::vk::Extent2D {
            width: output.width,
            height: output.height,
        };
        let alignment = AlignmentStage::new(
            directory,
            motion_profile,
            source.manifest(),
            isp.shading(),
            camera_motion::StreamEpoch(stream.0),
            extent,
        );
        Ok((
            Self {
                source,
                isp,
                neutral: NeutralTracker::new(fallback),
                sides: Sides::new(extent, settings),
                stream,
                shown: None,
                alignment,
            },
            summary,
        ))
    }
}

/// Показанный кадр.
pub(crate) struct ShownFrame {
    /// Отчёт для окна.
    pub report: FrameReport,
    /// Байты области кадра (для кода RAW под курсором).
    pub region: RecordedRegion,
}

/// Итог кадра.
pub(crate) struct FrameOutcome {
    /// Время сторон.
    pub timings: Vec<SideTiming>,
    /// Картинка окна (если её просили).
    pub composed: Option<ComposedFrame>,
    /// Картинки приборов (если приборы просили и кадр с показом).
    pub scopes: Option<ScopePictures>,
}

/// Обрабатывает кадр `index`. `reset_memory` — память стадий сбросить до кадра; `plan` — собрать картинку окна
/// (`None` — кадр разбега: только стороны).
pub(crate) fn run_frame(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    index: u64,
    reset_memory: bool,
    plan: Option<ComposePlan>,
    sides_needed: &[SideSource],
    path: IspPath,
) -> Result<FrameOutcome, FrameJobError> {
    let RecordedFrame { passport, regions, .. } = series.source.frame(index)?;
    let layout = series.isp.layout().clone();
    let region = take_region(regions, &layout.region)?;
    // Вид «Совмещение» считается только когда он показан (ленивый спрос): CPU готовит плоскости до отправки.
    let alignment_displays = plan.map_or_else(Vec::new, |plan| Sides::alignment_displays(plan.path, &plan.comparison));
    if !alignment_displays.is_empty() {
        series.alignment.prepare_frame(
            &kit.context,
            &CurrentFrame {
                index,
                passport: &passport,
                region: &region,
                gap_before: series.source.gap_before(index).cloned(),
            },
        )?;
    } else if plan.is_some() {
        // Вид не показан: его память (пирамида, плоскости, буферы) не держим до закрытия серии.
        series.alignment.release_memory();
    }
    let host = HostRawFrame::new(
        &kit.context,
        layout.width,
        layout.height,
        region.row_stride_bytes,
        &region.bytes,
    )?;
    let source = host.source();
    let (neutral, neutral_source) = series.neutral.neutral_for(index, &passport);
    let params = match path {
        IspPath::Quality => series.isp.quality_params(neutral)?,
        IspPath::Viewfinder => series.isp.viewfinder_params(neutral)?,
    };
    for side in sides_needed {
        series.sides.prepare_for_frame(*side, index, reset_memory);
        series.sides.quality(&kit.context, *side, &kit.registry)?;
    }
    if path == IspPath::Viewfinder {
        series.sides.viewfinder(&kit.context)?;
    }
    let removed_slots = plan.map_or_else(Vec::new, |plan| Sides::removed_slots(plan.path, &plan.comparison));
    for slot in &removed_slots {
        series
            .sides
            .removed_view(&kit.context, *slot)
            .map_err(SideError::from)?;
    }
    let input = VideoFrameInput {
        source: &source,
        params: &params,
        valid_area: layout.valid_area,
        stream: series.stream,
        sequence: passport.sequence.0,
        presentation_time_ns: 0,
    };
    let context = kit.context.clone();
    let composer = &mut kit.composer;
    let scopes = &mut kit.scopes;
    let sides = &mut series.sides;
    let alignment = &mut series.alignment;
    let scope_side = plan.and_then(|plan| plan.scopes.quality_side());
    let submitted = kit
        .submitter
        .submit(Vec::new(), |command_buffer| -> Result<(), FrameJobError> {
            source.record_acquire_for(&context, command_buffer, ConsumerStage::Compute);
            for side in sides_needed {
                if let Some(quality) = sides.existing_quality_mut(*side) {
                    quality.record(command_buffer, &input)?;
                }
            }
            if path == IspPath::Viewfinder
                && let Some(viewfinder) = sides.existing_viewfinder_mut()
            {
                viewfinder.record(command_buffer, &source, &params, layout.valid_area)?;
            }
            source.record_release_for(&context, command_buffer, ConsumerStage::Compute);
            for slot in &removed_slots {
                if let Some(plan) = plan {
                    sides.record_removed(*slot, command_buffer, plan.removed_gain)?;
                }
            }
            for display in &alignment_displays {
                if let Some(plan) = plan {
                    alignment.record(*display, command_buffer, plan.removed_gain)?;
                }
            }
            if let Some(source) = scope_side {
                let side = sides.existing_quality(source).ok_or(SideError::NoPicture)?;
                let (image, last_use) = side.picture()?;
                scopes.record(command_buffer, image, last_use)?;
            }
            if let Some(plan) = plan {
                record_compose(composer, sides, alignment, &plan, command_buffer)?;
            }
            Ok(())
        });
    let work = match submitted {
        Ok(work) => work,
        Err(error) => {
            if kit.composer.has_pending_frame() {
                kit.composer.abandon_unsubmitted()?;
            }
            return Err(submit_error(error));
        }
    };
    // Сначала дождаться GPU: пока он читает кадр, буфер `host` нельзя освобождать, поэтому никакой ранний выход
    // ошибкой не должен случиться до этой строки (бухгалтерия приёмников — после ожидания).
    let proof = wait_for(&kit.context, &mut kit.submitter, &work, kit.wait)?;
    for side in sides_needed {
        if let Some(quality) = series.sides.existing_quality_mut(*side) {
            quality.after_submit()?;
        }
    }
    series.sides.release_removed_after_fence()?;
    series.alignment.release_after_fence()?;
    let scope_pictures = match (scope_side, plan) {
        (Some(_), Some(plan)) => {
            kit.scopes.release_after_fence()?;
            Some(kit.scopes.read_pictures(plan.generation)?)
        }
        _ => None,
    };
    let mut timings = Vec::new();
    for side in sides_needed {
        if let Some(quality) = series.sides.existing_quality_mut(*side)
            && let Some(collected) = quality.collect()?
        {
            timings.push(side_timing(*side, &collected));
        }
        series.sides.note_processed(*side, index);
    }
    if path == IspPath::Viewfinder
        && let Some(viewfinder) = series.sides.existing_viewfinder_mut()
        && let Some(total_ms) = viewfinder.collect()?
    {
        timings.push(SideTiming {
            source: SideSource::Product,
            passes: vec![("viewfinder_fused".to_owned(), total_ms)],
            total_ms,
        });
    }
    let composed = match plan {
        Some(plan) => Some(kit.composer.take_frame(&proof, plan.generation)?),
        None => None,
    };
    if plan.is_some() {
        let capture = passport.capture.details().map(|details| &details.result);
        series.shown = Some(ShownFrame {
            report: FrameReport {
                index,
                sequence: passport.sequence.0,
                exposure_ms: capture
                    .and_then(|result| result.exposure_time)
                    .map(|time| time.as_secs_f64() * 1.0e3),
                iso: capture.and_then(|result| result.sensitivity_iso),
                gap_before: series.source.gap_before(index).cloned(),
                neutral: neutral_source,
            },
            region,
        });
    }
    Ok(FrameOutcome {
        timings,
        composed,
        scopes: scope_pictures,
    })
}

/// Собирает картинку окна заново из картинок, которые стороны уже держат (сменился вид, курсор, окно).
pub(crate) fn run_compose_only(
    kit: &mut GpuKit,
    series: &mut OpenSeries,
    plan: ComposePlan,
) -> Result<ComposedFrame, FrameJobError> {
    // Срезы лежат в буферах с последнего кадра: вид «что убрано» (смена усиления) пересобирается из них.
    let removed_slots = Sides::removed_slots(plan.path, &plan.comparison);
    for slot in &removed_slots {
        series
            .sides
            .removed_view(&kit.context, *slot)
            .map_err(SideError::from)?;
    }
    let alignment_displays = Sides::alignment_displays(plan.path, &plan.comparison);
    if !alignment_displays.is_empty() {
        // После сбоя GPU вида могли бросить: плоскости последнего ответа грузятся заново.
        series.alignment.restore_gpu(&kit.context)?;
    }
    let composer = &mut kit.composer;
    let sides = &mut series.sides;
    let alignment = &mut series.alignment;
    let submitted = kit.submitter.submit(Vec::new(), |command_buffer| {
        for slot in &removed_slots {
            sides.record_removed(*slot, command_buffer, plan.removed_gain)?;
        }
        // Плоскости лежат в буферах с последнего кадра: смена усиления или варианта пересобирается из них.
        for display in &alignment_displays {
            alignment.record(*display, command_buffer, plan.removed_gain)?;
        }
        record_compose(composer, sides, alignment, &plan, command_buffer)
    });
    let work = match submitted {
        Ok(work) => work,
        Err(error) => {
            if kit.composer.has_pending_frame() {
                kit.composer.abandon_unsubmitted()?;
            }
            return Err(submit_error(error));
        }
    };
    let proof = wait_for(&kit.context, &mut kit.submitter, &work, kit.wait)?;
    series.sides.release_removed_after_fence()?;
    series.alignment.release_after_fence()?;
    Ok(kit.composer.take_frame(&proof, plan.generation)?)
}

/// Значения под курсором: код RAW из байт кадра + выход сторон.
pub(crate) fn probe_report(series: &OpenSeries, path: IspPath, composed: &ComposedFrame) -> Option<ProbeReport> {
    let texels = composed.probe?;
    let shown = series.shown.as_ref()?;
    let layout = series.isp.layout();
    let [x, y] = texels.frame_pixel;
    // Видоискатель: пиксель картинки — ячейка 2×2 мозаики; показываем её левый верхний отсчёт.
    let cell_scale = match path {
        IspPath::Quality => 1,
        IspPath::Viewfinder => 2,
    };
    let (valid_x, valid_y) = (x * cell_scale, y * cell_scale);
    let buffer_x = layout.valid_area.left + valid_x;
    let buffer_y = layout.valid_area.top + valid_y;
    let code = raw10_code(
        &shown.region.bytes,
        shown.region.row_stride_bytes,
        layout.width,
        buffer_x,
        buffer_y,
    );
    let color = match series.isp.pattern().channel_at(valid_x, valid_y) {
        RgbChannel::Red => 'R',
        RgbChannel::Green => 'G',
        RgbChannel::Blue => 'B',
    };
    Some(ProbeReport {
        frame_pixel: texels.frame_pixel,
        raw: code.map(|code| (code, color)),
        left_rgb: Some(texels.left_rgb),
        right_rgb: Some(texels.right_rgb),
    })
}

/// Записывает сборку картинки окна по картинкам сторон.
fn record_compose(
    composer: &mut Composer,
    sides: &Sides,
    alignment: &AlignmentStage,
    plan: &ComposePlan,
    command_buffer: ash::vk::CommandBuffer,
) -> Result<(), FrameJobError> {
    let (left, right, frame) = match plan.path {
        IspPath::Quality => {
            // Одна сторона на всё окно: вторая не считается (`Sides::needed`), поэтому её картинки может не быть —
            // источник берётся показанный, как и в `Sides::needed`.
            let (left_source, right_source) = match plan.comparison.layout {
                ComparisonLayout::Single(side) => {
                    let only = plan.comparison.source(side);
                    (only, only)
                }
                ComparisonLayout::Shutter { .. } | ComparisonLayout::SideBySide => {
                    (plan.comparison.source(Side::Left), plan.comparison.source(Side::Right))
                }
            };
            let left = quality_source(sides, alignment, left_source)?;
            let right = quality_source(sides, alignment, right_source)?;
            (left, right, left.content())
        }
        IspPath::Viewfinder => {
            let image = sides
                .existing_viewfinder()
                .and_then(|viewfinder| viewfinder.image())
                .ok_or(SideError::NoPicture)?;
            let content = image.content_extent();
            let content = PixelExtent {
                width: content.width,
                height: content.height,
            };
            let source = ComposeSource::new(image.storage_image(), content, image.current_use())?;
            (source, source, content)
        }
    };
    let placement = Placement::new(plan.viewport, frame, plan.comparison.layout, plan.view);
    composer.record(
        command_buffer,
        &ComposeRequest {
            placement: &placement,
            viewport: plan.viewport,
            left,
            right,
            probe: plan.probe,
        },
    )?;
    Ok(())
}

fn quality_source<'a>(
    sides: &'a Sides,
    alignment: &'a AlignmentStage,
    source: SideSource,
) -> Result<ComposeSource<'a>, FrameJobError> {
    let (image, last_use) = match (source.removed_slot(), source.alignment_display()) {
        (Some(slot), _) => sides
            .existing_removed(slot)
            .ok_or(SideError::NoPicture)?
            .picture()
            .map_err(SideError::from)?,
        (None, Some(display)) => alignment.picture(display)?,
        (None, None) => sides.existing_quality(source).ok_or(SideError::NoPicture)?.picture()?,
    };
    let extent = image.extent();
    Ok(ComposeSource::new(
        image,
        PixelExtent {
            width: extent.width,
            height: extent.height,
        },
        last_use,
    )?)
}

fn take_region(regions: Vec<RecordedRegion>, name: &str) -> Result<RecordedRegion, FrameJobError> {
    regions
        .into_iter()
        .find(|region| region.name == name)
        .ok_or_else(|| FrameJobError::MissingRegion(name.to_owned()))
}

/// Ждёт работу не дольше `wait` и отдаёт доказательство завершения.
///
/// Не дождались за `wait` — GPU всё ещё может читать ресурсы кадра (буфер RAW, картинки сторон). Тогда движок
/// ждёт простоя устройства без срока: освободить ресурсы раньше — значит отдать GPU освобождённую память. Если
/// и простоя не дождаться (устройство потеряно), возвращается ошибка устройства.
fn wait_for(
    context: &GpuContext,
    submitter: &mut OneShotSubmitter,
    work: &gpu_vulkan::one_shot_queue::SubmittedWork,
    wait: Duration,
) -> Result<CompletedWork, FrameJobError> {
    // Работа в полёте одна (стенд ждёт каждый кадр), поэтому «дождаться всех» = дождаться этой.
    let drained = submitter.drain(wait)?;
    if let DrainOutcome::TimedOut { .. } = drained {
        context.wait_idle()?;
        return Err(FrameJobError::TimedOut(wait));
    }
    match submitter.poll(work) {
        WorkStatus::Completed(proof) => Ok(proof),
        WorkStatus::Pending => {
            context.wait_idle()?;
            Err(FrameJobError::TimedOut(wait))
        }
        WorkStatus::Failed(WorkFailure::Gpu(error)) => Err(FrameJobError::Gpu(error)),
        WorkStatus::Failed(WorkFailure::ForeignWork) => Err(FrameJobError::WorkLost("токен чужой очереди")),
        WorkStatus::Failed(WorkFailure::SlotLost) => Err(FrameJobError::WorkLost("слот потерян после ошибки GPU")),
    }
}

/// Ошибка отправки → ошибка кадра без потери смысла: ошибка записи — как есть, GPU — как ошибка GPU.
fn submit_error(error: SubmitError<FrameJobError>) -> FrameJobError {
    match error {
        SubmitError::Record(inner) => inner,
        SubmitError::Gpu(error) => FrameJobError::Gpu(error),
        SubmitError::CapacityExhausted { capacity } => FrameJobError::QueueFull { capacity },
    }
}

fn side_timing(source: SideSource, timings: &HeadroomTimings) -> SideTiming {
    SideTiming {
        source,
        passes: timings
            .passes
            .iter()
            .map(|pass| (pass.pass.label().to_owned(), pass.duration_ns as f64 / 1.0e6))
            .collect(),
        total_ms: timings.total_ns as f64 / 1.0e6,
    }
}
