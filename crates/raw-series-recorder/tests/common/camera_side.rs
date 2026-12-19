//! Сторона камеры в стенде: настоящий `RawFrameStream` с производителем кадров и подставной «железной» частью.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_contract::frame_passport::StreamPassport;
use camera_contract::raw_metadata::FullCaptureResultHandle;
use raw_frame_stream::{
    LosslessFrames, LosslessQueuePlan, OfferedFrame, RawFrameProducer, RawFrameStream, RawFrameStreamConfig,
    StreamEpoch, ViewfinderPoll,
};
use shell_contract::sync_fence::GpuWaitFence;

use super::camera::{
    BufferRegistry, CameraFrame, FakeFullResult, buffer_size_of, bytes_of_frame, capture_details_of, full_result_bytes,
    stream_passport,
};
use super::ports::{FakeFrameBytes, ReadGate};
use raw_series_recorder::FrameBytesPort;

/// Сколько ждём асинхронных событий в тестах, прежде чем признать зависание.
pub const WAIT: Duration = Duration::from_secs(15);

/// Ждёт условие до `WAIT`; по таймауту — паника с названием события.
pub fn wait_for(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !condition() {
        assert!(Instant::now() < deadline, "не дождались: {what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// Одна подставная камера: свой поток кадров, свой паспорт, свои «ручки поломок» порта чтения.
pub struct CameraSide {
    pub name: &'static str,
    salt: u8,
    offset_nanos: i64,
    frame_rate: u32,
    pub stream: RawFrameStream,
    producer: RawFrameProducer,
    epoch: Mutex<StreamEpoch>,
    passport: Mutex<Arc<StreamPassport>>,
    pub registry: Arc<BufferRegistry>,
    pub read_gate: Arc<ReadGate>,
    pub failing_sequences: Arc<Mutex<HashSet<u64>>>,
    pub reads: Arc<AtomicUsize>,
    pub panic_on_sequence: Arc<AtomicU64>,
    pub error_after_visit_sequences: Arc<Mutex<HashSet<u64>>>,
    pub port_delay_micros: Arc<AtomicU64>,
    /// Кадры, к которым камера НЕ присылает полный ответ.
    pub frames_without_full_result: Mutex<HashSet<u64>>,
    /// Выключатель полного ответа целиком.
    pub full_results_enabled: AtomicBool,
    /// Сколько кадров камера уже отдала (следующий получит этот номер).
    pub offered: AtomicU64,
    lossless: Mutex<Option<LosslessFrames>>,
    /// План очереди: по нему подключается потребитель следующей сцены.
    plan: LosslessQueuePlan,
}

impl CameraSide {
    pub fn new(name: &'static str, salt: u8, offset_nanos: i64, frame_rate: u32, plan: LosslessQueuePlan) -> Self {
        let stream = RawFrameStream::new(RawFrameStreamConfig {
            viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
            snapshot_ring_budget_bytes: 0,
            ..RawFrameStreamConfig::default()
        });
        // Порядок приложения: подключить потребителя, потом начать поток (пул вырастет на очередь).
        let lossless = stream.attach_lossless_consumer(plan);
        let producer = stream.producer();
        let passport = Arc::new(stream_passport(name, frame_rate));
        let epoch = producer.begin_stream(Arc::clone(&passport)).epoch;
        Self {
            name,
            salt,
            offset_nanos,
            frame_rate,
            stream,
            producer,
            epoch: Mutex::new(epoch),
            passport: Mutex::new(passport),
            registry: Arc::new(BufferRegistry::default()),
            read_gate: Arc::new(ReadGate::default()),
            failing_sequences: Arc::new(Mutex::new(HashSet::new())),
            reads: Arc::new(AtomicUsize::new(0)),
            panic_on_sequence: Arc::new(AtomicU64::new(u64::MAX)),
            error_after_visit_sequences: Arc::new(Mutex::new(HashSet::new())),
            port_delay_micros: Arc::new(AtomicU64::new(0)),
            frames_without_full_result: Mutex::new(HashSet::new()),
            full_results_enabled: AtomicBool::new(true),
            offered: AtomicU64::new(0),
            lossless: Mutex::new(Some(lossless)),
            plan,
        }
    }

    /// Потребитель очереди «ни одного молча» для очередной сцены. Первый — тот, что подключён при создании
    /// камеры; следующие подключаются заново, как это делает приложение на каждую новую сцену (старый
    /// потребитель отключился при уничтожении, очередь вернулась камере).
    pub fn take_lossless(&self) -> LosslessFrames {
        let first = self.lossless.lock().unwrap_or_else(PoisonError::into_inner).take();
        first.unwrap_or_else(|| self.stream.attach_lossless_consumer(self.plan))
    }

    /// Порт чтения буфера этой камеры.
    pub fn frame_bytes_port(&self) -> Box<dyn FrameBytesPort> {
        Box::new(FakeFrameBytes::new(
            Arc::clone(&self.registry),
            Arc::clone(&self.read_gate),
            Arc::clone(&self.failing_sequences),
            Arc::clone(&self.reads),
            Arc::clone(&self.panic_on_sequence),
            Arc::clone(&self.error_after_visit_sequences),
            Arc::clone(&self.port_delay_micros),
        ))
    }

    pub fn timestamp_of(&self, frame: u64) -> camera_contract::capture_result::SensorTimestamp {
        super::camera::timestamp_of(frame, self.offset_nanos)
    }

    pub fn bytes_of(&self, frame: u64) -> Vec<u8> {
        self.bytes_from(frame, self.name)
    }

    /// Байты кадра, который отдала камера `camera` (у разных камер кадр разного размера).
    pub fn bytes_from(&self, frame: u64, camera: &str) -> Vec<u8> {
        bytes_of_frame(frame, self.salt, buffer_size_of(camera).height)
    }

    pub fn full_result_of(&self, frame: u64) -> Vec<u8> {
        full_result_bytes(frame, self.salt)
    }

    /// Камера отдаёт следующий кадр (с метаданными и, если положено, с полным ответом). Возвращает его номер.
    pub fn offer_next_frame(&self) -> u64 {
        let frame = self.offered.fetch_add(1, Ordering::SeqCst);
        let camera = self
            .passport
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .camera
            .clone();
        let payload = Arc::new(self.bytes_from(frame, camera.as_str()));
        self.registry.register(&payload);
        let now = Instant::now();
        let epoch = *self.epoch.lock().unwrap_or_else(PoisonError::into_inner);
        self.producer.offer_frame(
            epoch,
            OfferedFrame {
                sensor_timestamp: self.timestamp_of(frame),
                acquire_fence: GpuWaitFence::already_signaled(),
                frame: Box::new(CameraFrame { payload }),
            },
            now,
        );
        let full_result: Option<FullCaptureResultHandle> = (self.full_results_enabled.load(Ordering::SeqCst)
            && !self
                .frames_without_full_result
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&frame))
        .then(|| Arc::new(FakeFullResult(self.full_result_of(frame))) as FullCaptureResultHandle);
        self.producer.offer_capture_result_with_full_result(
            epoch,
            capture_details_of(frame, self.offset_nanos),
            full_result,
            now,
        );
        self.poll_viewfinder();
        frame
    }

    /// Ждёт, пока рекордер вынул из очереди и вернул камере всё, что ему отдано (копия сделана или кадр выброшен).
    /// Камера свободна от рекордера: `frames` новых кадров не попадают ни в чью очередь, брака нет, все
    /// лизинги возвращены. Так проверяется, что отказ или конец сцены отпустил камеру, а не только что лизинги
    /// не текут (поток ещё мог бы держать очередь).
    pub fn assert_free_of_recorder(&self, frames: u64) {
        let before = self.stream.counters();
        for _ in 0..frames {
            self.offer_next_frame();
        }
        self.settle();
        let after = self.stream.counters();
        assert_eq!(
            after.lossless_frames_queued, before.lossless_frames_queued,
            "камера всё ещё ставит кадры в чужую очередь"
        );
        assert_eq!(
            after.lossless_defects, before.lossless_defects,
            "очередь прежней сцены ещё ловит брак"
        );
        self.assert_no_leaked_leases();
    }

    pub fn settle(&self) {
        wait_for("рекордер разобрал очередь кадров", || {
            self.stream.counters().frames_outstanding == 0
        });
    }

    /// Отдаёт `count` кадров по одному, каждый дожидается разбора рекордером.
    pub fn offer_settled(&self, count: u64) {
        for _ in 0..count {
            self.offer_next_frame();
            self.settle();
        }
    }

    /// Камера не донесла `count` кадров (HAL потерял буферы): их метки пропускаются, поток их не видит.
    pub fn skip_camera_frames(&self, count: u64) {
        self.offered.fetch_add(count, Ordering::SeqCst);
    }

    /// Поток перезапущен (смена объектива, переворот): новый паспорт — новый сегмент в сцене.
    /// `camera` — камера нового потока (может быть той же).
    pub fn restart_stream(&self, camera: &str) {
        let passport = Arc::new(stream_passport(camera, self.frame_rate));
        let epoch = self.producer.begin_stream(Arc::clone(&passport)).epoch;
        *self.epoch.lock().unwrap_or_else(PoisonError::into_inner) = epoch;
        *self.passport.lock().unwrap_or_else(PoisonError::into_inner) = passport;
    }

    /// Поток перезапущен с тем же паспортом (тот же `Arc`): эпоха новая, а паспорт кадров прежний. Так камера не
    /// делает, но сцена от этого не зависит: выброшенные кадры обязаны получить сегмент, где их можно назвать.
    pub fn restart_stream_keeping_passport(&self) {
        let passport = Arc::clone(&self.passport.lock().unwrap_or_else(PoisonError::into_inner));
        let epoch = self.producer.begin_stream(passport).epoch;
        *self.epoch.lock().unwrap_or_else(PoisonError::into_inner) = epoch;
    }

    /// Поток закончен: камеры больше нет.
    pub fn end_stream(&self) {
        let epoch = *self.epoch.lock().unwrap_or_else(PoisonError::into_inner);
        self.producer.end_stream(epoch);
    }

    /// Кадр видоискателя: берём и сразу возвращаем (так делает рендер).
    pub fn poll_viewfinder(&self) -> bool {
        match self.stream.viewfinder().poll_for_vsync(Instant::now()) {
            ViewfinderPoll::NewFrame(lease) => {
                lease.release_unused();
                true
            }
            ViewfinderPoll::NoNewFrame | ViewfinderPoll::StreamInactive => false,
        }
    }

    /// Главный инвариант лизинга: ничего не утекло и не висит.
    pub fn assert_no_leaked_leases(&self) {
        wait_for("кадры вернулись камере", || {
            while self.poll_viewfinder() {}
            self.stream.counters().frames_outstanding == 0
        });
        let counters = self.stream.counters();
        assert_eq!(counters.leaked_leases, 0, "утечка лизингов: {counters:?}");
        assert_eq!(
            counters.frames_outstanding, 0,
            "кадры не вернулись камере: {counters:?}"
        );
    }
}
