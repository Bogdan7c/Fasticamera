//! Кэш импортов буферов камеры и НАСТОЯЩИЙ поток кадров: камера гоняет по кругу весь пул reader-а (`maxImages`),
//! рендер берёт кадры видоискателя и импортирует их. Ёмкость кэша выводится из размера пула, который поток кладёт
//! в лизинг (`camera_import_sizing`), поэтому в установившемся режиме повторных импортов нет, а раньше при
//! константе 12 и пуле 37 (4K60: 4 + 2 + 12 + 6 + 1 + 8 + 4) каждый кадр импортировался заново.
//!
//! Импорт Vulkan подменён счётным fake-бэкендом (на ПК нет `AHardwareBuffer`): проверяется ровно то, что решает кэш
//! и размер пула, — сколько раз буфер был импортирован.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть сигнал о провале"
)]

mod camera_rig;
mod support;
mod vulkan_support;

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use camera_rig::stream_passport;
use gpu_vulkan::hardware_buffer_cache::{
    HardwareBufferId, HardwareBufferImportCache, ImportBackend, ImportCacheCounters, ImportLayout, SubmissionSerial,
};
use gpu_vulkan::sync::GpuWaitFence;
use raw_frame_stream::{
    OfferedFrame, ProducerFrame, RawFrameLease, RawFrameStream, RawFrameStreamConfig, ReleaseFences, StreamEpoch,
    VideoPoolDemand, ViewfinderPacing, ViewfinderPoll,
};
use render_loop::camera_import_sizing::follow_reader_pool;
use render_loop::vulkan_backend::VulkanBackendConfig;
use shell_contract::hardware_buffer::BorrowedHardwareBuffer;

/// Типичный взвод стабилизированной записи 4K60: look-ahead 8 + 3 слота шагов + 1 запас.
const STABILIZED_4K60: VideoPoolDemand = VideoPoolDemand {
    look_ahead_frames: 8,
    in_flight_frames: 4,
    queue: raw_frame_stream::VideoQueueDemand::PhotoDepth,
};
/// Период кадров 60 к/с.
const FRAME_PERIOD: Duration = Duration::from_micros(16_667);
const LAYOUT: ImportLayout = ImportLayout::SampledImageR16Uint { width: 64, height: 48 };

/// Бэкенд, который «импортирует» без Vulkan: нужен только счёт импортов кэша.
struct CountingBackend;

impl ImportBackend for CountingBackend {
    type Source = ();
    type Import = ();
    type Error = Infallible;

    fn import(&mut self, _id: HardwareBufferId, _source: &(), _layout: ImportLayout) -> Result<(), Infallible> {
        Ok(())
    }
}

/// Буфер камеры: возвращается в свободную очередь reader-а (модель `AImageReader`: освобождённый буфер встаёт в хвост).
struct PoolFrame {
    storage: Option<Box<u8>>,
    free: Arc<Mutex<VecDeque<Box<u8>>>>,
}

// SAFETY: указатель из `hardware_buffer` указывает на `storage`, живой до `return_to_producer` (контракт трейта).
unsafe impl ProducerFrame for PoolFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        let storage = self.storage.as_ref().expect("буфер на месте до возврата");
        let pointer = NonNull::from(&**storage).cast::<c_void>();
        // SAFETY: `storage` живёт, пока жив `self`; заимствование ограничено `&self`.
        unsafe { BorrowedHardwareBuffer::from_raw(pointer) }
    }

    fn return_to_producer(mut self: Box<Self>, _release: ReleaseFences) {
        if let Some(storage) = self.storage.take() {
            self.free
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push_back(storage);
        }
    }
}

/// Камера одной эпохи: пул из `max_images` буферов, которые гоняются по кругу.
struct CameraPool {
    free: Arc<Mutex<VecDeque<Box<u8>>>>,
    epoch: StreamEpoch,
    next_timestamp: i64,
}

impl CameraPool {
    fn new(stream: &RawFrameStream, passport: &Arc<camera_contract::frame_passport::StreamPassport>) -> Self {
        let start = stream.producer().begin_stream(Arc::clone(passport));
        let buffers = usize::try_from(start.pool.reader_max_images()).expect("влезает в usize");
        let free = (0..buffers).map(|_| Box::new(0_u8)).collect();
        Self {
            free: Arc::new(Mutex::new(free)),
            epoch: start.epoch,
            next_timestamp: 1_000_000,
        }
    }

    /// Камера выдаёт следующий кадр из свободных буферов. `false` — пул исчерпан (камера пропускает кадр).
    fn deliver_next_frame(&mut self, stream: &RawFrameStream, now: Instant) -> bool {
        let Some(storage) = self.free.lock().unwrap_or_else(PoisonError::into_inner).pop_front() else {
            return false;
        };
        self.next_timestamp += 16_666_667;
        let frame = OfferedFrame {
            sensor_timestamp: camera_contract::capture_result::SensorTimestamp::from_nanos(self.next_timestamp),
            acquire_fence: GpuWaitFence::already_signaled(),
            frame: Box::new(PoolFrame {
                storage: Some(storage),
                free: Arc::clone(&self.free),
            }),
        };
        stream.producer().offer_frame(self.epoch, frame, now);
        true
    }
}

/// Рендер: кэш импортов и порядок серий сабмитов.
struct RenderImports {
    cache: HardwareBufferImportCache<CountingBackend>,
    follow_pool: bool,
    submission: u64,
    distinct_buffers: HashSet<u64>,
}

impl RenderImports {
    fn new(follow_pool: bool) -> Self {
        // Начальная ёмкость — прежняя константа 12; следующая за пулом версия её подменит первым же лизингом.
        let initial = VulkanBackendConfig::DEFAULT_CAMERA_IMPORT_CACHE_CAPACITY;
        Self {
            cache: HardwareBufferImportCache::new(CountingBackend, initial),
            follow_pool,
            submission: 0,
            distinct_buffers: HashSet::new(),
        }
    }

    /// Как `AndroidCameraImporter::import_frame`: подогнать кэш под пул кадра и получить импорт его буфера.
    fn import(&mut self, lease: &RawFrameLease) {
        if self.follow_pool {
            follow_reader_pool(&mut self.cache, lease.reader_pool());
        }
        self.submission += 1;
        let address = lease.hardware_buffer().as_ptr().as_ptr() as usize as u64;
        self.distinct_buffers.insert(address);
        self.cache
            .acquire(
                HardwareBufferId(address),
                &(),
                LAYOUT,
                SubmissionSerial(self.submission),
            )
            .expect("импорт fake-бэкенда не падает");
        // GPU заканчивает кадр до следующего тика.
        self.cache.retire_completed(SubmissionSerial(self.submission));
    }
}

fn stream_with(demand: VideoPoolDemand) -> RawFrameStream {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        // Кадры публикуются по истечении ожидания пары: результатов в тесте нет, важны только буферы.
        pairing_timeout_ms: 1,
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        ..RawFrameStreamConfig::default()
    });
    stream.set_video_pool_demand(demand).expect("в пределах");
    stream
}

/// Крутит камеру и рендер `ticks` кадров по 60 к/с; возвращает, сколько кадров рендер импортировал.
fn run_frames(stream: &RawFrameStream, camera: &mut CameraPool, render: &mut RenderImports, ticks: u32) -> u32 {
    let mut now = Instant::now();
    let viewfinder = stream.viewfinder();
    let mut imported = 0;
    for _ in 0..ticks {
        assert!(
            camera.deliver_next_frame(stream, now),
            "пул камеры не должен исчерпываться: потребитель возвращает кадры вовремя"
        );
        // Опрос чуть позже прихода: ожидание пары (1 мс) истекает, кадр уходит в ячейку видоискателя.
        let poll_at = now + Duration::from_millis(2);
        if let ViewfinderPoll::NewFrame(lease) = viewfinder.poll_for_vsync(poll_at) {
            render.import(&lease);
            lease.release_unused();
            imported += 1;
        }
        now += FRAME_PERIOD;
    }
    imported
}

fn counters_of(render: &RenderImports) -> ImportCacheCounters {
    render.cache.counters()
}

#[test]
fn cache_sized_from_the_reader_pool_never_reimports_at_4k60() {
    let stream = stream_with(STABILIZED_4K60);
    let passport = Arc::new(stream_passport());
    let mut camera = CameraPool::new(&stream, &passport);
    let pool_buffers = camera.free.lock().expect("замок").len();
    assert_eq!(pool_buffers, 37, "4K60: 4 + 2 + 12 + 6 + 1 + 8 + 4");
    let mut render = RenderImports::new(true);

    let imported = run_frames(&stream, &mut camera, &mut render, 37 * 40);

    let counters = counters_of(&render);
    assert!(imported >= 37 * 38, "кадры реально дошли до импорта: {imported}");
    assert!(
        render.distinct_buffers.len() >= pool_buffers - 1,
        "камера гоняла по кругу почти весь пул: {} из {pool_buffers}",
        render.distinct_buffers.len()
    );
    assert_eq!(counters.reimports, 0, "{counters:?}");
    assert_eq!(
        counters.misses,
        render.distinct_buffers.len() as u64,
        "каждый буфер импортирован ровно один раз за все круги"
    );
    assert_eq!(counters.evictions, 0, "{counters:?}");
    assert!(render.cache.capacity().get() >= pool_buffers, "ёмкость покрывает пул");
}

#[test]
fn fixed_capacity_twelve_thrashes_on_the_same_stream_which_is_the_phone_symptom() {
    let stream = stream_with(STABILIZED_4K60);
    let passport = Arc::new(stream_passport());
    let mut camera = CameraPool::new(&stream, &passport);
    let mut render = RenderImports::new(false);

    let imported = run_frames(&stream, &mut camera, &mut render, 37 * 40);

    let counters = counters_of(&render);
    assert!(
        counters.reimports * 10 >= u64::from(imported) * 8,
        "при ёмкости 12 и пуле 37 повторно импортируется подавляющее большинство кадров: {counters:?}, кадров {imported}"
    );
    assert_eq!(render.cache.capacity().get(), 12);
}

#[test]
fn cache_follows_the_pool_when_a_video_demand_arms_and_the_stream_restarts() {
    let stream = stream_with(VideoPoolDemand::default());
    let passport = Arc::new(stream_passport());
    let mut render = RenderImports::new(true);

    // PHOTO без видеозапаса: пул 25.
    let mut photo_camera = CameraPool::new(&stream, &passport);
    let photo_pool = photo_camera.free.lock().expect("замок").len();
    run_frames(&stream, &mut photo_camera, &mut render, photo_pool as u32 * 20);
    assert_eq!(counters_of(&render).reimports, 0);
    let photo_capacity = render.cache.capacity().get();
    assert!(photo_capacity >= photo_pool);

    // Взвод видео и перезапуск потока: новый reader, пул 37; кэш растёт сам, без команд.
    stream.set_video_pool_demand(STABILIZED_4K60).expect("в пределах");
    let mut video_camera = CameraPool::new(&stream, &passport);
    let video_pool = video_camera.free.lock().expect("замок").len();
    assert!(video_pool > photo_pool);
    run_frames(&stream, &mut video_camera, &mut render, video_pool as u32 * 20);

    let counters = counters_of(&render);
    assert_eq!(
        counters.reimports, 0,
        "смена пула не приводит к перегрузке: {counters:?}"
    );
    assert!(
        render.cache.capacity().get() >= video_pool,
        "ёмкость выросла вместе с пулом"
    );
    assert!(render.cache.capacity().get() > photo_capacity);
}
