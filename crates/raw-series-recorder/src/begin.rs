//! Начало серии: от команды до первого кадра и созданного каталога.
//!
//! Первый кадр — ворота: только по нему известны камера (имя серии), раскладка буфера (область
//! кадра), точный размер кадра (проверка места) и частота потока (оценка числа кадров).
//! Поэтому `begin` отвечает после первого кадра. Живая камера даёт его за десятки миллисекунд;
//! при остановленной камере `begin` ждёт не дольше `first_frame_timeout_ms` и отвечает отказом
//! (вызывающему из потока интерфейса стоит это учитывать).

use std::fs;
use std::time::Instant;

use raw_frame_stream::LosslessPoll;
use raw_series::layout::{frame_bytes, resolve_regions};
use raw_series::{
    BufferLayout, RegionRequest, RequestedSeries, SeriesLength, SeriesStamp, SeriesStart, SeriesWriteError,
    SeriesWriter,
};

use crate::crops::place_crop;
use crate::environment::collect_facts;
use crate::flash_stage::{FlashStage, FramesWriter};
use crate::gyro_feed::GyroFeed;
use crate::lease_guard::LeaseGuard;
use crate::ports::StreamLossTotals;
use crate::request::{BeginOutcome, CropSize, RegionPlan, SeriesRequest, SeriesTarget, UnavailableReason};
use crate::series::RecordingSeries;
use crate::series_name::{series_name, unused_series_location};
use crate::window::SeriesWindow;
use crate::worker::RecorderContext;

/// Название области «весь кадр» в серии.
const FULL_FRAME_REGION_NAME: &str = "full";

const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// Серия создана, первый кадр у нас в руках.
pub(crate) struct BegunSeries {
    pub(crate) series: RecordingSeries,
    pub(crate) first_frame: LeaseGuard,
}

/// Готовит серию. `Err` — готовый ответ `begin` (кадр возвращён, приём выключен, каталога нет).
pub(crate) fn prepare_series(context: &RecorderContext, request: &SeriesRequest) -> Result<BegunSeries, BeginOutcome> {
    let refused = |reason| BeginOutcome::Unavailable(reason);
    fs::create_dir_all(&context.series_root)
        .map_err(|error| refused(UnavailableReason::StorageUnknown(format!("каталог серий: {error}"))))?;

    // Брак прошлой серии, не забранный ею, к этой серии не относится.
    let stale_defects = context.lossless.drain_defects();
    if !stale_defects.is_empty() {
        tracing::debug!(
            count = stale_defects.len(),
            "рекордер серий: отброшен брак прошлой серии"
        );
    }
    // Снимок счётчика исчерпаний пула ДО включения приёма: всё, что случится после, относится к этой серии.
    // Потери камеры снимком не берутся: их несёт каждый кадр, рекордер складывает их по кадрам серии.
    let losses_at_start = context.stream_loss.loss_totals();
    context.lossless.start_receiving();

    let begun = begin_after_receiving_started(context, request, losses_at_start);
    if begun.is_err() {
        // Отказ после включения приёма: приём выключаем, кадры очереди возвращаем камере.
        context.lossless.stop_receiving();
    }
    begun
}

fn begin_after_receiving_started(
    context: &RecorderContext,
    request: &SeriesRequest,
    losses_at_start: StreamLossTotals,
) -> Result<BegunSeries, BeginOutcome> {
    let first_frame = await_first_frame(context)?;
    let passport = first_frame.lease().passport();
    let camera = passport.stream.camera.clone();
    let (first_sequence, first_timestamp) = (passport.sequence, passport.sensor_timestamp);
    let frames_per_second = passport.stream.frame_rate.frames_per_second();

    let layout = context
        .frame_bytes
        .read_buffer_layout(first_frame.lease())
        .map_err(|failure| BeginOutcome::Unavailable(UnavailableReason::BufferUnreadable(failure.message)))?;
    let region_requests = region_requests_for(context, request, &first_frame, &layout)?;
    let regions = resolve_regions(&layout, &region_requests)
        .map_err(|error| BeginOutcome::Unavailable(UnavailableReason::RegionsRejected(error.to_string())))?;
    let bytes_per_frame = frame_bytes(&regions);

    // Место: серия целиком плюс запас. Меряем и тепло одним сбором фактов — они же идут в манифест.
    // Оценка — по полезным байтам кадра: добивка записи до блока прямой записи (< 4 КиБ на кадр,
    // < 1 МиБ на серию в 3 с) заведомо покрыта запасом `free_space_reserve_bytes` (256 МиБ).
    let start_facts = collect_facts(context);
    let free_bytes = start_facts.free_space_bytes.ok_or_else(|| {
        BeginOutcome::Unavailable(UnavailableReason::StorageUnknown(
            "свободное место не узнать, писать вслепую нельзя".to_owned(),
        ))
    })?;
    let needed_bytes = needed_bytes_for(request.target, frames_per_second, bytes_per_frame)
        .saturating_add(context.config.free_space_reserve_bytes);
    if free_bytes < needed_bytes {
        return Err(BeginOutcome::NotEnoughSpace {
            free_bytes,
            needed_bytes,
        });
    }

    let wall_clock = context.wall_clock.now();
    let (series_id, directory) = unused_series_location(&context.series_root, &series_name(&wall_clock.local, &camera))
        .ok_or_else(|| {
            BeginOutcome::Unavailable(UnavailableReason::StorageFailed(
                "в одну секунду создано слишком много серий с одним именем".to_owned(),
            ))
        })?;
    let start = SeriesStart {
        series_id: series_id.clone(),
        origin: request.origin.clone(),
        requested: RequestedSeries {
            length: requested_length(request.target),
            regions: region_requests,
        },
        environment: context.environment.clone(),
        stream: std::sync::Arc::clone(&first_frame.lease().passport().stream),
        buffer: layout,
        // Метка начала — метка первого кадра на часах BOOTTIME, как у гироскопа и кадров.
        started: SeriesStamp {
            boottime: shell_contract::clock::BoottimeNanos::from_nanos(first_timestamp.as_nanos()),
            wall_clock_millis: wall_clock.unix_millis,
        },
        start_facts,
    };
    let writer = create_writer(context, &directory, start, free_bytes, needed_bytes)?;
    let flash = FlashStage::start(writer, context.config.staging_slots).map_err(|error| {
        remove_unfinished_directory(&directory);
        BeginOutcome::Unavailable(UnavailableReason::StorageFailed(format!(
            "поток записи на флеш не запущен: {error}"
        )))
    })?;

    let gyro = GyroFeed::starting_before(
        std::sync::Arc::clone(&context.motion),
        first_timestamp,
        context.config.gyro_margin_before(),
    );
    let window = SeriesWindow::opened_by(first_sequence, first_timestamp, request.target);
    Ok(BegunSeries {
        series: RecordingSeries::new(series_id, directory, flash, window, gyro, losses_at_start),
        first_frame,
    })
}

/// Ждёт первый кадр после включения приёма.
fn await_first_frame(context: &RecorderContext) -> Result<LeaseGuard, BeginOutcome> {
    let started_waiting = Instant::now();
    loop {
        if context.shared.is_cancel_requested() {
            return Err(BeginOutcome::Unavailable(UnavailableReason::Cancelled));
        }
        match context.lossless.wait_next(context.config.wait_tick()) {
            LosslessPoll::Frame(lease) => return Ok(LeaseGuard::new(lease)),
            LosslessPoll::Interrupted(interruption) => {
                return Err(BeginOutcome::Unavailable(UnavailableReason::StreamInterrupted(
                    interruption.cause,
                )));
            }
            LosslessPoll::NotReceiving => {
                return Err(BeginOutcome::Unavailable(UnavailableReason::ReceivingStopped));
            }
            LosslessPoll::TimedOut => {
                let waited = started_waiting.elapsed();
                if waited >= context.config.first_frame_timeout() {
                    return Err(BeginOutcome::Unavailable(UnavailableReason::NoFrameArrived { waited }));
                }
            }
        }
    }
}

/// Области серии из запроса: весь кадр или вырезки внутри полезной области потока.
fn region_requests_for(
    context: &RecorderContext,
    request: &SeriesRequest,
    first_frame: &LeaseGuard,
    layout: &BufferLayout,
) -> Result<Vec<RegionRequest>, BeginOutcome> {
    let crops = match &request.regions {
        RegionPlan::FullFrame => return Ok(vec![RegionRequest::whole_buffer(FULL_FRAME_REGION_NAME)]),
        RegionPlan::Crops(crops) => crops,
    };
    let valid_area = first_frame.lease().passport().stream.valid_area;
    crops
        .iter()
        .map(|crop| {
            let requested_size = match crop.size {
                CropSize::ConfigDefault => camera_contract::geometry::PixelSize::new(
                    context.config.default_crop_width_px,
                    context.config.default_crop_height_px,
                ),
                CropSize::Explicit(size) => size,
            };
            place_crop(valid_area, layout, crop.placement, requested_size)
                .map(|rect| RegionRequest::crop(crop.placement.region_name(), rect))
                .map_err(|error| BeginOutcome::Unavailable(UnavailableReason::RegionsRejected(error.to_string())))
        })
        .collect()
}

/// Сколько байт займёт серия: оценка числа кадров × размер кадра. Длина в секундах считается по
/// частоте потока с запасом в один кадр (кадр на границе окна).
fn needed_bytes_for(target: SeriesTarget, frames_per_second: u32, bytes_per_frame: u64) -> u64 {
    let frames: u64 = match target {
        SeriesTarget::ByFrames(count) => u64::from(count.get()),
        SeriesTarget::ByDuration(duration) => {
            let whole_and_partial =
                (duration.as_nanos().saturating_mul(u128::from(frames_per_second))).div_ceil(NANOS_PER_SECOND);
            u64::try_from(whole_and_partial).unwrap_or(u64::MAX).saturating_add(1)
        }
    };
    frames.saturating_mul(bytes_per_frame)
}

fn requested_length(target: SeriesTarget) -> SeriesLength {
    match target {
        SeriesTarget::ByDuration(duration) => SeriesLength::Duration {
            millis: u64::try_from(duration.as_millis()).unwrap_or(u64::MAX),
        },
        SeriesTarget::ByFrames(count) => SeriesLength::Frames { count: count.get() },
    }
}

/// Создаёт писатель. Нехватка места при создании — тот же отказ «мало места», что и до него.
fn create_writer(
    context: &RecorderContext,
    directory: &std::path::Path,
    start: SeriesStart,
    free_bytes: u64,
    needed_bytes: u64,
) -> Result<FramesWriter, BeginOutcome> {
    let created = SeriesWriter::create_with_frames_sink(directory, start, |frames_path| {
        context.frames_storage.open_frames_sink(frames_path)
    });
    created.map_err(|error: SeriesWriteError| {
        remove_unfinished_directory(directory);
        if error.is_out_of_space() {
            BeginOutcome::NotEnoughSpace {
                free_bytes,
                needed_bytes,
            }
        } else {
            BeginOutcome::Unavailable(UnavailableReason::StorageFailed(error.to_string()))
        }
    })
}

/// Недосозданный каталог убираем: серии «в процессе» без единого кадра читателю не нужны.
fn remove_unfinished_directory(directory: &std::path::Path) {
    if let Err(cleanup) = fs::remove_dir_all(directory)
        && cleanup.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%cleanup, "рекордер серий: недосозданный каталог серии не удалён");
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;
    use std::time::Duration;

    use super::*;

    #[test]
    fn duration_estimate_rounds_up_and_adds_the_boundary_frame() {
        let by_duration = SeriesTarget::ByDuration(Duration::from_millis(3_000));
        assert_eq!(needed_bytes_for(by_duration, 60, 100), (180 + 1) * 100);
        let partial = SeriesTarget::ByDuration(Duration::from_millis(1_010));
        assert_eq!(
            needed_bytes_for(partial, 60, 100),
            (61 + 1) * 100,
            "60,6 кадра → 61, плюс граничный"
        );
    }

    #[test]
    fn frame_count_estimate_is_exact() {
        let by_frames = SeriesTarget::ByFrames(NonZeroU32::new(7).expect("семь"));
        assert_eq!(needed_bytes_for(by_frames, 60, 1_000), 7_000);
    }

    #[test]
    fn estimate_saturates_instead_of_overflowing() {
        let by_frames = SeriesTarget::ByFrames(NonZeroU32::MAX);
        assert_eq!(needed_bytes_for(by_frames, 60, u64::MAX), u64::MAX);
    }
}
