//! Камера ПК-платформы: подставной бэкенд движка и «оператор камеры» — поток, который играет сенсор.
//!
//! `FakeBackendControl` даёт движку бэкенд, но кадров в поток RAW он не кладёт: у настоящей камеры кадры идут
//! мимо бэкенда (reader сессии → поток кадров), а результаты — в движок через колбэки. Оператор делает то же:
//! пока у бэкенда стоит повторяющийся запрос, он раз в кадр предлагает потоку кадр и результат, а движку
//! присылает те же покадровые данные. Метки сенсора — «сейчас» на часах BOOTTIME, как у настоящего HAL: именно
//! по ним рекордер видео решает, какой кадр первый в файле.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use camera_android::{BackendDiagnostics, CpuAccessProbe};
use camera_contract::capture_result::{CaptureResultMeta, FrameNumber, SensorTimestamp};
use camera_contract::frame_passport::FrameCaptureDetails;
use camera_contract::three_a::{RequestOrigin, ThreeAResultState};
use camera_core::backend::BackendEvent;
use camera_core::fake::FakeBackendControl;
use camera_core::request_controls::ExposurePlan;
use camera_core::white::WhiteStart;
use fasticamera::app_assembly::{
    CameraPlatform, CameraPlatformParts, CameraPlatformRequest, DualCameraSupport, SceneCameraSupport,
};
use raw_frame_stream::{OfferedFrame, ProducerFrame, RawFrameProducer, ReleaseFences, StreamEpoch};
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;
use shell_contract::sync_fence::GpuWaitFence;
use shell_contract::time_source::SharedTimeSource;

use super::calls::{CallLog, names};
use super::scene::{capture_color_hints, passport_arc};

/// Период кадра оператора: 30 к/с — частота файла плана видео в тесте.
const FRAME_PERIOD: Duration = Duration::from_millis(33);
/// Выдержка и ISO кадра, когда у запроса нет ручной экспозиции (автоэкспозиция камеры).
const AUTO_EXPOSURE_TIME: Duration = Duration::from_millis(10);
const AUTO_EXPOSURE_ISO: u32 = 100;

/// Что оператор сделал: счётчики, по которым тест видит, что камера действительно «снимала».
#[derive(Default)]
struct OperatorCounters {
    frames_offered: AtomicU64,
    frames_returned: AtomicU64,
    streams_begun: AtomicU64,
}

/// Ручка оператора у теста: счётчики и остановка потока.
#[derive(Clone)]
pub struct CameraOperator {
    counters: Arc<OperatorCounters>,
    stop: Arc<AtomicBool>,
    /// Камера замолчала: сессия открыта, а кадры и результаты не идут (для сторожа «камера молчит»).
    silent: Arc<AtomicBool>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
    control: Arc<FakeBackendControl>,
}

impl CameraOperator {
    pub fn new(control: Arc<FakeBackendControl>) -> Self {
        Self {
            counters: Arc::new(OperatorCounters::default()),
            stop: Arc::new(AtomicBool::new(false)),
            silent: Arc::new(AtomicBool::new(false)),
            thread: Arc::new(Mutex::new(None)),
            control,
        }
    }

    /// Сколько кадров оператор положил в поток кадров.
    pub fn frames_offered(&self) -> u64 {
        self.counters.frames_offered.load(Ordering::Acquire)
    }

    /// Сколько кадров поток вернул оператору (кадр прошёл через потребителей и освобождён).
    pub fn frames_returned(&self) -> u64 {
        self.counters.frames_returned.load(Ordering::Acquire)
    }

    /// Сколько потоков (эпох) оператор начал: по одному на сессию камеры.
    pub fn streams_begun(&self) -> u64 {
        self.counters.streams_begun.load(Ordering::Acquire)
    }

    /// Останавливает поток оператора и дожидается его конца. Повторный вызов безвреден.
    pub fn stop_and_join(&self) {
        self.stop.store(true, Ordering::Release);
        let thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(thread) = thread
            && thread.join().is_err()
        {
            eprintln!("поток оператора камеры упал");
        }
    }

    /// Перестать отдавать кадры, не закрывая поток.
    pub fn fall_silent(&self) {
        self.silent.store(true, Ordering::Release);
    }

    fn start(&self, producer: RawFrameProducer, time: SharedTimeSource) {
        let silent = Arc::clone(&self.silent);
        let counters = Arc::clone(&self.counters);
        let stop = Arc::clone(&self.stop);
        let control = Arc::clone(&self.control);
        let spawned = thread::Builder::new()
            .name("pc-test-camera-operator".to_owned())
            .spawn(move || run_operator(&producer, &control, &counters, &stop, &silent, &time))
            .expect("поток оператора камеры создаётся");
        *self.thread.lock().unwrap_or_else(PoisonError::into_inner) = Some(spawned);
    }
}

/// Камера ПК как часть платформы.
pub struct PcCameraPlatform {
    pub operator: CameraOperator,
    pub calls: CallLog,
}

impl CameraPlatform for PcCameraPlatform {
    fn backend_parts(self: Box<Self>, request: CameraPlatformRequest<'_>) -> CameraPlatformParts {
        self.calls.note(names::CAMERA_BACKEND_PARTS);
        // Кадры основной камеры оператор кладёт в основной поток; вторичный (фронталка Dual-Cam) ему не нужен.
        self.operator.start(request.primary_frames, request.time);
        CameraPlatformParts {
            factory: self.operator.control.factory(),
            diagnostics: Arc::new(BackendDiagnostics::new(4)),
            cpu_access_probe: CpuAccessProbe::disarmed(),
            // Во второй камере и в частях для RAW-сцены ПК-платформа не нуждается: оба «нет» — штатные ответы.
            dual_camera: DualCameraSupport::Absent,
            scene: SceneCameraSupport::Absent,
            white_start: WhiteStart::AppLaunch,
        }
    }
}

/// Кадр подставной камеры: буфера нет, есть только метка, по которой его потом опознают.
struct WallFrame {
    storage: Box<u8>,
    returned: Arc<OperatorCounters>,
}

// SAFETY: указатель из `hardware_buffer` указывает на `storage`, который живёт, пока жив `self` (до возврата
// производителю). Ни импортёр ПК-теста, ни другие потребители указатель не разыменовывают.
unsafe impl ProducerFrame for WallFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        let pointer = NonNull::from(&*self.storage).cast::<c_void>();
        // SAFETY: см. комментарий к `unsafe impl`: `storage` живёт не меньше заимствования.
        unsafe { BorrowedHardwareBuffer::from_raw(pointer) }
    }

    fn return_to_producer(self: Box<Self>, _release: ReleaseFences) {
        self.returned.frames_returned.fetch_add(1, Ordering::AcqRel);
    }
}

/// Тело потока оператора.
fn run_operator(
    producer: &RawFrameProducer,
    control: &Arc<FakeBackendControl>,
    counters: &Arc<OperatorCounters>,
    stop: &AtomicBool,
    silent: &AtomicBool,
    time: &SharedTimeSource,
) {
    // Эпоха потока и поколение сессии, для которой она начата.
    let mut stream: Option<(camera_core::backend::SessionGeneration, StreamEpoch)> = None;
    let mut frame_number: i64 = 0;
    while !stop.load(Ordering::Acquire) {
        thread::sleep(FRAME_PERIOD);
        let session = control.current_session_generation();
        // Сессия закрылась (перенастройка под видео, смена камеры): прежний поток кончился.
        if session.is_none() {
            if let Some((_, epoch)) = stream.take() {
                producer.end_stream(epoch);
            }
            continue;
        }
        let (Some(session), Some(camera)) = (session, control.open_camera()) else {
            continue;
        };
        // Новая сессия — новый поток кадров: так делает бэкенд телефона при каждом `configure_session`.
        if stream.is_none_or(|(known, _)| known != session) {
            if let Some((_, epoch)) = stream.take() {
                producer.end_stream(epoch);
            }
            let started = producer.begin_stream(passport_arc(camera));
            counters.streams_begun.fetch_add(1, Ordering::AcqRel);
            stream = Some((session, started.epoch));
        }
        let Some((_, epoch)) = stream else { continue };
        // Кадры идут, только пока у бэкенда стоит повторяющийся запрос.
        let Some(standing) = standing_request(control) else {
            continue;
        };
        if silent.load(Ordering::Acquire) {
            continue;
        }
        let sensor_ts = time.boottime().expect("часы читаются").as_nanos();
        frame_number += 1;
        let details = frame_details(frame_number, sensor_ts, &standing);
        offer_to_stream(producer, epoch, details, sensor_ts, time.instant(), counters);
        // Движок получает результат кадра теми же данными, что поток кадров (так у настоящего колбэка бэкенда).
        control.send_event(BackendEvent::CaptureCompleted {
            session,
            result: details.result,
        });
    }
    if let Some((_, epoch)) = stream {
        producer.end_stream(epoch);
    }
}

/// Повторяющийся запрос, стоящий у бэкенда: номер, метка экспозиции и числа выдержки.
struct StandingRequest {
    ticket: Option<camera_contract::request_ticket::RequestTicket>,
    stamp: camera_contract::exposure_stamp::ExposureStamp,
    exposure_time: Duration,
    iso: u32,
}

fn standing_request(control: &FakeBackendControl) -> Option<StandingRequest> {
    let (_, controls) = control.repeating_request()?;
    let (exposure_time, iso) = match controls.exposure {
        ExposurePlan::Sensor { exposure_time, iso } => (exposure_time.duration(), iso.value()),
        _ => (AUTO_EXPOSURE_TIME, AUTO_EXPOSURE_ISO),
    };
    Some(StandingRequest {
        ticket: control.repeating_ticket(),
        stamp: controls.exposure_stamp,
        exposure_time,
        iso,
    })
}

/// Покадровые данные: что камера сообщила бы о кадре (эхо запроса, метка сенсора) и подсказки цвета.
fn frame_details(frame_number: i64, sensor_ts: i64, standing: &StandingRequest) -> FrameCaptureDetails {
    let mut three_a = ThreeAResultState::unreported(RequestOrigin::Repeating).with_exposure_stamp(standing.stamp);
    if let Some(ticket) = standing.ticket {
        three_a = three_a.with_request_ticket(ticket);
    }
    FrameCaptureDetails {
        result: CaptureResultMeta {
            frame_number: FrameNumber(frame_number),
            sensor_timestamp: Some(SensorTimestamp::from_nanos(sensor_ts)),
            exposure_time: Some(standing.exposure_time),
            sensitivity_iso: Some(standing.iso),
            reported_frame_duration: None,
            rolling_shutter_skew: None,
            three_a,
        },
        color: capture_color_hints(),
    }
}

/// Кладёт кадр и его результат в поток кадров.
fn offer_to_stream(
    producer: &RawFrameProducer,
    epoch: StreamEpoch,
    details: FrameCaptureDetails,
    sensor_ts: i64,
    now: Instant,
    counters: &Arc<OperatorCounters>,
) {
    producer.offer_frame(
        epoch,
        OfferedFrame {
            sensor_timestamp: SensorTimestamp::from_nanos(sensor_ts),
            acquire_fence: GpuWaitFence::already_signaled(),
            frame: Box::new(WallFrame {
                storage: Box::new(0),
                returned: Arc::clone(counters),
            }),
        },
        now,
    );
    producer.offer_capture_result(epoch, details, now);
    counters.frames_offered.fetch_add(1, Ordering::AcqRel);
}
