//! Подготовка сцены (E98): всё дорогое делается ЗАРАНЕЕ, до границы S.
//!
//! Порядок и почему он такой:
//! 1. проверка настроек и состава потоков — дёшево, до любого ввода-вывода;
//! 2. «зонд»: приём включается, ждём по одному кадру на поток, читаем раскладку буфера и возвращаем кадр
//!    камере; приём выключается обратно (очередь не копится, пока мы создаём файлы);
//! 3. место: предел сцены = min(конфиг, свободно − запас); меньше разгона и минимальной полезной части — отказ;
//! 4. писатель сцены, части настроек, описания камер, потоки и датчики в формате;
//! 5. ячейки, каналы, потоки; приём включается ПОСЛЕДНИМ шагом — кадры до границы возвращаются камере сразу.
//!
//! При отказе приём на всех потоках выключен, потоки не запущены; каталог сцены и манифест остаются
//! приложению (оно откатывает старт целиком).

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::mpsc::channel;

use camera_contract::frame_passport::StreamPassport;
use frame_journal::JournalSink;
use frame_journal::record::SceneJournalId;
use raw_frame_stream::LosslessPoll;
use raw_series::reference::{ReferenceRoom, ReferenceWriter};
use raw_series::scene::{SceneId, SceneLimits, SceneStart, SceneStream, SceneWriter, WarmUpPlan};
use raw_series::{BufferLayout, DurableWrite, RecordingEnvironment, SeriesOrigin, SeriesStamp};

use shell_contract::clock::BoottimeNanos;
use shell_contract::time_source::SharedTimeSource;

use crate::capacity::record_bytes_per_frame;
use crate::cells::CellPool;
use crate::config::SceneRecorderConfig;
use crate::end_latch::EndLatch;
use crate::environment::collect_facts;
use crate::gate::SceneGate;
use crate::lease_guard::LeaseGuard;
use crate::limits::{StreamRate, minimum_scene_bytes, scene_limit, spare_after_scene, total_bytes_per_second};
use crate::parts::{ConfigSnapshot, ReferenceTrackRequest, SceneParts, ScenePorts, StreamInput};
use crate::reference_lane::ReferenceLane;
use crate::refusal::PrepareRefusal;
use crate::scene::{PreparedScene, SceneLaunch};
use crate::sensor_feed::SensorFeed;
use crate::sensor_lane::SensorLane;
use crate::shared::SceneShared;
use crate::status::SharedStatus;
use crate::stream_change::{camera_name, stream_source};
use crate::stream_worker::{self, StreamWorkerParts};
use crate::timed_sink::{StorageClock, TimedSink};
use crate::writer_commands::WriterCommand;
use crate::writer_stage::{self, FramesWriter, WriterStageParts};

/// Поток, у которого уже есть паспорт и раскладка буфера из пробного кадра.
struct ProbedStream {
    input: StreamInput,
    passport: Arc<StreamPassport>,
    layout: BufferLayout,
    /// Сколько байт в секунду этот поток пишет (по номинальной частоте паспорта).
    rate: StreamRate,
}

/// Запрос без потоков кадров (их забирают зонд и потоки стадии A).
struct SceneRequest {
    scene_id: SceneId,
    directory: std::path::PathBuf,
    origin: SeriesOrigin,
    environment: RecordingEnvironment,
    build_revision: Option<String>,
    config: SceneRecorderConfig,
    config_snapshots: Vec<ConfigSnapshot>,
    journal: JournalSink,
    reference_frames: ReferenceTrackRequest,
}

/// Писатель, открытый и наполненный всем, что известно до границы.
struct OpenedScene {
    writer: FramesWriter,
    limit_bytes: u64,
    sensor_lanes: Vec<SensorLane>,
    storage_clock: Arc<StorageClock>,
    reference: Option<ReferenceWriter>,
}

/// Готовит сцену. Блокирует вызывающего (ждёт кадры, пишет файлы): зовётся не с потока интерфейса.
pub fn prepare(parts: SceneParts, ports: &ScenePorts) -> Result<PreparedScene, PrepareRefusal> {
    validate_request(&parts)?;
    let journal_id =
        SceneJournalId::new(parts.scene_id.as_str()).map_err(|error| PrepareRefusal::InvalidJournalSceneId {
            scene_id: parts.scene_id.as_str().to_owned(),
            message: error.to_string(),
        })?;
    let (request, inputs, sensors) = split(parts);
    let probed = probe_streams(inputs, &request.config, &ports.time)?;
    let opened = open_scene(&request, &probed, sensors, ports)?;
    launch(request, probed, opened, journal_id, ports)
}

// --- Проверка запроса и разбор на части ------------------------------------------------------------------

fn validate_request(parts: &SceneParts) -> Result<(), PrepareRefusal> {
    parts.config.validate()?;
    let mut seen = HashSet::new();
    for input in &parts.streams {
        if !seen.insert(input.stream) {
            return Err(PrepareRefusal::DuplicateStream { stream: input.stream });
        }
    }
    if !seen.contains(&SceneStream::Main) {
        return Err(PrepareRefusal::NoMainStream);
    }
    Ok(())
}

fn split(parts: SceneParts) -> (SceneRequest, Vec<StreamInput>, Vec<SensorFeed>) {
    let request = SceneRequest {
        scene_id: parts.scene_id,
        directory: parts.directory,
        origin: parts.origin,
        environment: parts.environment,
        build_revision: parts.build_revision,
        config: parts.config,
        config_snapshots: parts.config_snapshots,
        journal: parts.journal,
        reference_frames: parts.reference_frames,
    };
    (request, parts.streams, parts.sensors)
}

// --- Зонд потоков -----------------------------------------------------------------------------------------

/// Ждёт по одному кадру на поток, читает паспорт и раскладку, возвращает кадр камере и выключает приём.
fn probe_streams(
    inputs: Vec<StreamInput>,
    config: &SceneRecorderConfig,
    time: &SharedTimeSource,
) -> Result<Vec<ProbedStream>, PrepareRefusal> {
    let mut probed = Vec::with_capacity(inputs.len());
    for input in inputs {
        let outcome = probe_one(&input, config, time);
        // Приём выключаем при любом исходе: очередь не должна копиться, пока готовится сцена.
        input.frames.stop_receiving();
        let (passport, layout, rate) = outcome?;
        probed.push(ProbedStream {
            input,
            passport,
            layout,
            rate,
        });
    }
    Ok(probed)
}

fn probe_one(
    input: &StreamInput,
    config: &SceneRecorderConfig,
    time: &SharedTimeSource,
) -> Result<(Arc<StreamPassport>, BufferLayout, StreamRate), PrepareRefusal> {
    input.frames.start_receiving();
    let deadline = time.instant() + config.first_frame_timeout();
    loop {
        let left = deadline.saturating_duration_since(time.instant());
        if left.is_zero() {
            return Err(PrepareRefusal::NoFrameFromCamera {
                stream: input.stream,
                waited_ms: config.first_frame_timeout_ms,
            });
        }
        // Ждём кадр короткими настоящими отрезками и заново сверяем срок по часам приложения: пустое ожидание само
        // по себе срок не истощает (часы могут стоять).
        match input.frames.wait_next(time.real_wait(left).min(config.wait_tick())) {
            LosslessPoll::Frame(lease) => {
                // Страж вернёт кадр камере при любом выходе, в том числе ошибке чтения раскладки.
                let guard = LeaseGuard::new(lease);
                let layout = input.frame_bytes.read_buffer_layout(guard.lease()).map_err(|failure| {
                    PrepareRefusal::LayoutUnreadable {
                        stream: input.stream,
                        message: failure.message,
                    }
                })?;
                let passport = Arc::clone(&guard.lease().passport().stream);
                guard.give_back_unused();
                let rate = nominal_rate(input.stream, &passport, &layout)?;
                return Ok((passport, layout, rate));
            }
            // Прерывания и пустые ожидания до первого кадра — не отказ: ждём дальше до срока.
            LosslessPoll::Interrupted(_) | LosslessPoll::TimedOut => {}
            LosslessPoll::NotReceiving => {
                return Err(PrepareRefusal::NoFrameFromCamera {
                    stream: input.stream,
                    waited_ms: config.first_frame_timeout_ms,
                });
            }
        }
    }
}

/// Номинальная скорость потока: полезные байты кадра × частота из паспорта.
fn nominal_rate(
    stream: SceneStream,
    passport: &StreamPassport,
    layout: &BufferLayout,
) -> Result<StreamRate, PrepareRefusal> {
    let record_bytes_per_frame =
        record_bytes_per_frame(layout).map_err(|message| PrepareRefusal::LayoutUnreadable { stream, message })?;
    Ok(StreamRate {
        record_bytes_per_frame,
        frames_per_second: passport.frame_rate.frames_per_second(),
    })
}

// --- Место, писатель, части сцены --------------------------------------------------------------------------

fn open_scene(
    request: &SceneRequest,
    probed: &[ProbedStream],
    sensors: Vec<SensorFeed>,
    ports: &ScenePorts,
) -> Result<OpenedScene, PrepareRefusal> {
    let config = &request.config;
    std::fs::create_dir_all(&request.directory).map_err(|error| PrepareRefusal::Storage {
        message: format!("каталог сцены не создан: {error}"),
    })?;
    let SpaceBudget {
        limit_bytes,
        spare_bytes,
    } = space_budget(request, probed, ports)?;
    // Часы не прочитались — ноль, как и раньше: вызов не падает, а ноль заметен в манифесте как явный сбой.
    let started_boottime = ports.time.boottime().unwrap_or_else(|error| {
        tracing::error!(%error, "рекордер сцены: часы CLOCK_BOOTTIME не прочитаны, время начала сцены нулевое");
        BoottimeNanos::from_nanos(0)
    });
    let start = SceneStart {
        scene_id: request.scene_id.clone(),
        origin: request.origin.clone(),
        environment: request.environment.clone(),
        build_revision: request.build_revision.clone(),
        started: SeriesStamp {
            boottime: started_boottime,
            wall_clock_millis: ports.date.unix_millis(),
        },
        start_facts: collect_facts(ports.thermal.as_ref(), ports.free_space.as_ref(), &request.directory),
        limits: SceneLimits {
            scene_bytes: limit_bytes,
            segment_bytes: config.segment_limit_bytes.min(limit_bytes),
        },
        warm_up: WarmUpPlan {
            duration_nanos: u64::try_from(config.warm_up().as_nanos()).unwrap_or(u64::MAX),
        },
    };
    let storage = Arc::clone(&ports.frames_storage);
    // Приёмник файла кадров с часами: стадия записи по ним отделяет время накопителя от прочей работы писателя.
    let storage_clock = Arc::new(StorageClock::default());
    let sink_clock = Arc::clone(&storage_clock);
    let mut writer: FramesWriter = SceneWriter::create_with_frames_sink(&request.directory, start, move |path| {
        let inner = storage.open_frames_sink(path)?;
        let timed: Box<dyn DurableWrite + Send> = Box::new(TimedSink::new(inner, Arc::clone(&sink_clock)));
        Ok(timed)
    })
    .map_err(storage_refusal)?;
    for snapshot in &request.config_snapshots {
        writer
            .store_config(snapshot.part.clone(), &snapshot.json_text)
            .map_err(storage_refusal)?;
    }
    for stream in probed {
        open_stream_with_description(&mut writer, stream, ports)?;
    }
    let sensor_lanes = open_sensors(&mut writer, sensors)?;
    let reference = open_reference_track(&mut writer, request, spare_bytes);
    Ok(OpenedScene {
        reference,
        writer,
        limit_bytes,
        sensor_lanes,
        storage_clock,
    })
}

/// Дорожка эталонов, если её просили. Отказ открыть сцену не отменяет: эталон — первая жертва (FR76).
fn open_reference_track(
    writer: &mut FramesWriter,
    request: &SceneRequest,
    spare_bytes: u64,
) -> Option<ReferenceWriter> {
    if request.reference_frames == ReferenceTrackRequest::Off {
        return None;
    }
    writer
        .open_reference_track(ReferenceRoom {
            own_limit_bytes: request.config.reference_frames.limit_bytes,
            spare_bytes,
        })
        .inspect_err(|error| tracing::error!(%error, "рекордер сцены: файлы эталонов не открыты, сцена идёт без них"))
        .ok()
}

/// Как делится накопитель: сколько берёт сцена (кадры сенсора) и сколько остаётся кадрам-эталонам сверх неё.
struct SpaceBudget {
    limit_bytes: u64,
    spare_bytes: u64,
}

/// Бюджет накопителя и проверка, что в предел сцены вмещаются разгон и минимальная полезная часть.
fn space_budget(
    request: &SceneRequest,
    probed: &[ProbedStream],
    ports: &ScenePorts,
) -> Result<SpaceBudget, PrepareRefusal> {
    let config = &request.config;
    let free_bytes =
        ports
            .free_space
            .free_bytes(&request.directory)
            .map_err(|error| PrepareRefusal::FreeSpaceUnknown {
                message: error.to_string(),
            })?;
    let limit_bytes = scene_limit(config.scene_limit_bytes, free_bytes, config.free_space_reserve_bytes);
    let rates: Vec<StreamRate> = probed.iter().map(|stream| stream.rate).collect();
    let needed_bytes = minimum_scene_bytes(total_bytes_per_second(&rates), config.warm_up(), config.min_useful());
    if limit_bytes < needed_bytes {
        return Err(PrepareRefusal::NotEnoughSpace {
            free_bytes,
            available_bytes: limit_bytes,
            needed_bytes,
        });
    }
    Ok(SpaceBudget {
        limit_bytes,
        spare_bytes: spare_after_scene(free_bytes, config.free_space_reserve_bytes, limit_bytes),
    })
}

fn open_stream_with_description(
    writer: &mut FramesWriter,
    stream: &ProbedStream,
    ports: &ScenePorts,
) -> Result<(), PrepareRefusal> {
    writer
        .open_stream(
            stream.input.stream,
            stream_source(Arc::clone(&stream.passport), stream.layout),
        )
        .map_err(storage_refusal)?;
    let camera = camera_name(&stream.passport);
    let description = ports
        .camera_descriptions
        .full_description(&stream.passport.camera)
        .map_err(|error| PrepareRefusal::CameraDescriptionUnavailable {
            camera: camera.clone(),
            message: error.to_string(),
        })?;
    writer
        .store_camera_description(&camera, &description)
        .map_err(storage_refusal)
}

/// Датчики открываются в формате здесь; читатели откроются позже, когда известна метка первого кадра.
fn open_sensors(writer: &mut FramesWriter, sensors: Vec<SensorFeed>) -> Result<Vec<SensorLane>, PrepareRefusal> {
    let mut lanes = Vec::with_capacity(sensors.len());
    for feed in sensors {
        let id = writer.open_sensor(feed.descriptor.clone()).map_err(storage_refusal)?;
        lanes.push(SensorLane::new(id, feed));
    }
    Ok(lanes)
}

fn storage_refusal(error: raw_series::scene::SceneWriteError) -> PrepareRefusal {
    PrepareRefusal::Storage {
        message: error.to_string(),
    }
}

// --- Запуск потоков -----------------------------------------------------------------------------------------

/// Собирает общее состояние, ячейки и каналы, запускает стадию B и потоки кадров; приём включается последним.
fn launch(
    request: SceneRequest,
    probed: Vec<ProbedStream>,
    opened: OpenedScene,
    journal_id: SceneJournalId,
    ports: &ScenePorts,
) -> Result<PreparedScene, PrepareRefusal> {
    let OpenedScene {
        writer,
        limit_bytes,
        sensor_lanes,
        storage_clock,
        reference,
    } = opened;
    let config = request.config;
    let latch = Arc::new(EndLatch::default());
    let gate = Arc::new(SceneGate::new(Arc::clone(&latch)));
    let rates: Vec<StreamRate> = probed.iter().map(|stream| stream.rate).collect();
    let status = Arc::new(SharedStatus::new(
        Arc::clone(&gate),
        Arc::clone(&latch),
        probed
            .iter()
            .any(|stream| stream.input.stream == SceneStream::Secondary),
        limit_bytes,
        total_bytes_per_second(&rates),
        config.warm_up(),
    ));
    let shared = Arc::new(SceneShared {
        gate,
        latch: Arc::clone(&latch),
        status,
        journal: request.journal,
        config: config.clone(),
        time: Arc::clone(&ports.time),
        descriptions: Arc::clone(&ports.camera_descriptions),
    });
    let (commands, command_receiver) = channel::<WriterCommand>();
    let audio_queued_items = Arc::new(AtomicUsize::new(0));
    let losses_at_start = ports.stream_loss.loss_totals();

    // Ячейки: у каждого потока свой пул под свою раскладку.
    let mut recycle = BTreeMap::new();
    let mut workers = Vec::with_capacity(probed.len());
    for stream in probed {
        let stager = writer.frame_stager(stream.input.stream).map_err(storage_refusal)?;
        let (pool, recycle_to) = CellPool::new(stager, config.staging_cells.get());
        recycle.insert(stream.input.stream, recycle_to);
        workers.push(StreamWorkerParts {
            stream: stream.input.stream,
            lossless: stream.input.frames,
            frame_bytes: stream.input.frame_bytes,
            pool,
            layout: stream.layout,
            passport: Arc::clone(&stream.passport),
            commands: commands.clone(),
            shared: Arc::clone(&shared),
            known_cameras: HashSet::from([camera_name(&stream.passport)]),
        });
    }
    let expected_streams = workers.len();
    let max_writer_backlog = config.reference_frames.max_writer_backlog_frames;
    let reference_lane = reference.and_then(|track| {
        ReferenceLane::spawn(track, Arc::clone(&shared.status), max_writer_backlog)
            .inspect_err(
                |error| tracing::error!(%error, "рекордер сцены: поток эталонов не запущен, сцена идёт без них"),
            )
            .ok()
    });
    let writer_thread = writer_stage::spawn(WriterStageParts {
        writer,
        commands: command_receiver,
        recycle,
        sensor_lanes,
        expected_streams,
        latch: Arc::clone(&latch),
        status: Arc::clone(&shared.status),
        journal: shared.journal.clone(),
        audio_queued_items: Arc::clone(&audio_queued_items),
        config,
        storage_clock,
    })
    .map_err(|error| PrepareRefusal::ThreadSpawn {
        message: error.to_string(),
    })?;

    let mut frame_threads = Vec::with_capacity(expected_streams);
    let mut spawn_failure = None;
    for worker in workers {
        let stream = worker.stream;
        if spawn_failure.is_some() {
            // Поток не запущен, но стадия B ждёт от него «закрыто».
            notify_stream_never_started(&commands, stream);
            continue;
        }
        // Приём включается последним шагом: до этого кадры камера отдавала только зонду.
        worker.lossless.start_receiving();
        match stream_worker::spawn(worker) {
            Ok(handle) => frame_threads.push((stream, handle)),
            Err(error) => {
                spawn_failure = Some(error.to_string());
                notify_stream_never_started(&commands, stream);
            }
        }
    }
    if let Some(message) = spawn_failure {
        latch.decide(raw_series::scene::SceneEnding::WriteFailed {
            message: format!("поток кадров не запущен: {message}"),
        });
        // Запущенные потоки видят конец и выходят; писатель отдаётся и просто закрывается без итога.
        for (_, handle) in frame_threads {
            let _ = handle.join();
        }
        let _ = writer_thread.join();
        return Err(PrepareRefusal::ThreadSpawn { message });
    }
    Ok(PreparedScene::launched(SceneLaunch {
        scene_id: request.scene_id,
        directory: request.directory,
        journal_id,
        shared,
        commands,
        audio_queued_items,
        reference_lane,
        writer_thread,
        frame_threads,
        scenes_ports: ports.clone(),
        losses_at_start,
    }))
}

fn notify_stream_never_started(commands: &std::sync::mpsc::Sender<WriterCommand>, stream: SceneStream) {
    if commands.send(WriterCommand::StreamClosed(stream)).is_err() {
        tracing::debug!(%stream, "рекордер сцены: стадия записи уже закрыта");
    }
}
