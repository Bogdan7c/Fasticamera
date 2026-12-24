//! Тесты ожидания ответа рендера на видеофото: кадр сохраняется, отказ рендера доходит с причиной, брошенный и
//! молчащий запросы различимы (раньше оба выглядели как «таймаут GPU»).

use std::sync::Mutex;
use std::time::Instant;

use render_loop::viewfinder::{ABANDONED_WITHOUT_ANSWER, VideoStillCaptureResult, VideoStillPixels};
use shell_contract::still_media::{
    EncodeError, HeifAvailability, HeifEncodeSettings, HeifEncoderService, HeifSurfaceEncoder, MediaStoreError,
    PendingMedia, PublishedMedia,
};

use camera_contract::geometry::PixelSize;
use still_contract::shot::{OwnedPixels, Rgba8Image};

use super::*;
use crate::viewfinder_control::{ControlDelivery, RenderAdjustment};

/// Короткое ожидание для тестов (боевое — 5 с).
const TEST_WAITS: StillWaits = StillWaits {
    gpu_answer: Duration::from_millis(80),
};

/// Журнал опубликованных файлов фальшивого MediaStore: (uri, байты).
type PublishedLog = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// Что фальшивый рендер делает с запросом видеофото.
enum RenderBehavior {
    /// Отвечает кадром `JPEG` 2×1.
    Serve,
    /// Отвечает кадром `JPEG` над ЗАДАННЫМ хранилищем (проверка: приложение не копирует байты кадра).
    ServeImage(Rgba8Image),
    /// Отвечает отказом с причиной.
    Refuse(&'static str),
    /// Уничтожает команду, не отвечая (ответ даёт только `Drop` ответчика).
    Abandon,
    /// Держит ответчика живым и молчит.
    StayMute,
}

struct ScriptedRender {
    behavior: RenderBehavior,
    held: Mutex<Vec<VideoProbeCommand>>,
}

impl ScriptedRender {
    fn render(behavior: RenderBehavior) -> Arc<dyn RenderControl> {
        Arc::new(Self {
            behavior,
            held: Mutex::new(Vec::new()),
        })
    }
}

impl RenderControl for ScriptedRender {
    fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
        ControlDelivery::Delivered
    }

    fn ui_overlay(&self, _command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
        ControlDelivery::Delivered
    }

    fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
        let VideoProbeCommand::CaptureVideoStill(request) = command else {
            return ControlDelivery::Delivered;
        };
        match &self.behavior {
            RenderBehavior::Serve => {
                let _ = request.responder.send(Ok(VideoStillCaptureResult {
                    kind: VideoStillKind::Jpeg,
                    width: 2,
                    height: 1,
                    pixels: VideoStillPixels::owned_rgba8(2, 1, vec![9; 8]).expect("8 байт = 2x1 RGBA"),
                    sensor_timestamp_nanos: 5,
                    sequence: 1,
                }));
            }
            RenderBehavior::ServeImage(image) => {
                let size = image.size();
                let _ = request.responder.send(Ok(VideoStillCaptureResult {
                    kind: VideoStillKind::Jpeg,
                    width: size.width,
                    height: size.height,
                    pixels: VideoStillPixels::Rgba8(image.clone()),
                    sensor_timestamp_nanos: 5,
                    sequence: 1,
                }));
            }
            RenderBehavior::Refuse(reason) => {
                let _ = request.responder.send(Err((*reason).to_owned()));
            }
            RenderBehavior::Abandon => drop(request),
            RenderBehavior::StayMute => self
                .held
                .lock()
                .expect("замок")
                .push(VideoProbeCommand::CaptureVideoStill(request)),
        }
        ControlDelivery::Delivered
    }
}

#[derive(Default)]
struct FakeStore {
    published: PublishedLog,
}

struct FakePending {
    uri: String,
    bytes: Vec<u8>,
    published: PublishedLog,
}

impl PendingMedia for FakePending {
    fn uri(&self) -> &str {
        &self.uri
    }
    fn write_all(&mut self, bytes: &[u8]) -> Result<(), MediaStoreError> {
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }
    fn publish(self: Box<Self>) -> Result<PublishedMedia, MediaStoreError> {
        self.published
            .lock()
            .expect("замок")
            .push((self.uri.clone(), self.bytes.clone()));
        Ok(PublishedMedia { uri: self.uri })
    }
    fn discard(self: Box<Self>) {}
}

impl MediaStoreService for FakeStore {
    fn create_pending(&self, request: &PendingMediaRequest) -> Result<Box<dyn PendingMedia>, MediaStoreError> {
        Ok(Box::new(FakePending {
            uri: format!("content://test/{}", request.display_name),
            bytes: Vec::new(),
            published: Arc::clone(&self.published),
        }))
    }
}

struct FakeJpeg;

impl JpegCompressor for FakeJpeg {
    fn compress(&self, rgba: &[u8], _width: u32, _height: u32, _quality: u8) -> Result<Vec<u8>, EncodeError> {
        Ok(rgba.iter().map(|byte| byte.wrapping_add(1)).collect())
    }
}

/// HEIF в этих тестах не открывается: идёт путь `JPEG`.
struct UnusedHeif;

impl HeifEncoderService for UnusedHeif {
    fn open(
        &self,
        _target: &dyn PendingMedia,
        _settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        Err(EncodeError::NotAttached)
    }
}

/// Платформа без кодера HEIF (настольная сборка).
struct MissingHeif;

impl HeifEncoderService for MissingHeif {
    fn availability(&self) -> HeifAvailability {
        HeifAvailability::Unavailable
    }

    fn open(
        &self,
        _target: &dyn PendingMedia,
        _settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        Err(EncodeError::NotAttached)
    }
}

#[test]
fn a_heif_video_still_without_a_codec_is_published_as_jpeg() {
    let (mut services, published) = services();
    services.heif = Arc::new(MissingHeif);
    let render = ScriptedRender::render(RenderBehavior::Serve);
    let outcome =
        start_video_still_with_waits(&services, &render, VideoStillFormatChoice::Heif, shot(2, 1), TEST_WAITS)
            .expect("запрос принят")
            .recv_timeout(Duration::from_secs(2))
            .expect("рабочий поток ответил")
            .expect("фото сохранено");

    assert_eq!(outcome.kind, VideoStillKind::Jpeg);
    assert!(outcome.uri.ends_with("_VID.jpg"), "{}", outcome.uri);
    let published = published.lock().expect("замок");
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].1, vec![10; 8], "в файл ушло сжатое компрессором JPEG");
}

/// Кодер HEIF, принимающий только пиксели (настольная сборка): в «файл» кладёт поворот и саму картинку.
struct PixelHeif {
    fails: bool,
}

impl HeifEncoderService for PixelHeif {
    fn availability(&self) -> HeifAvailability {
        HeifAvailability::EncodesPixels
    }

    fn open(
        &self,
        _target: &dyn PendingMedia,
        _settings: &HeifEncodeSettings,
    ) -> Result<Box<dyn HeifSurfaceEncoder>, EncodeError> {
        Err(EncodeError::NotAttached)
    }

    fn encode_rgba(&self, rgba: &[u8], settings: &HeifEncodeSettings) -> Result<Vec<u8>, EncodeError> {
        if self.fails {
            return Err(EncodeError::Platform("программа упала".to_owned()));
        }
        let mut file = vec![u8::try_from(settings.rotation_degrees / 90).expect("0..4")];
        file.extend_from_slice(rgba);
        Ok(file)
    }
}

fn run_pixel_heif_still(fails: bool) -> (Result<VideoStillCaptureOutcome, String>, PublishedLog) {
    let (mut services, published) = services();
    services.heif = Arc::new(PixelHeif { fails });
    let render = ScriptedRender::render(RenderBehavior::Serve);
    let turned = VideoStillShot {
        rotation_degrees: 90,
        ..shot(2, 1)
    };
    let result = start_video_still_with_waits(&services, &render, VideoStillFormatChoice::Heif, turned, TEST_WAITS)
        .expect("запрос принят")
        .recv_timeout(Duration::from_secs(2))
        .expect("рабочий поток ответил");
    (result, published)
}

#[test]
fn a_heif_video_still_from_pixels_is_published_as_heic_with_the_recording_rotation() {
    let (result, published) = run_pixel_heif_still(false);

    let outcome = result.expect("фото сохранено");
    assert!(outcome.uri.ends_with("_VID.HEIC"), "{}", outcome.uri);
    let published = published.lock().expect("замок");
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].1, [[1].as_slice(), &[9; 8]].concat());
}

#[test]
fn a_failed_pixel_heif_video_still_reports_the_reason_and_publishes_nothing() {
    let (result, published) = run_pixel_heif_still(true);

    let reason = result.expect_err("кодер упал");
    assert!(
        reason.contains("HEIF") && reason.contains("программа упала"),
        "{reason}"
    );
    assert!(published.lock().expect("замок").is_empty());
}

fn services() -> (VideoStillPlatformServices, PublishedLog) {
    let store = Arc::new(FakeStore::default());
    let published = Arc::clone(&store.published);
    (
        VideoStillPlatformServices {
            media_store: store,
            heif: Arc::new(UnusedHeif),
            jpeg: Arc::new(FakeJpeg),
        },
        published,
    )
}

fn run_jpeg_still(behavior: RenderBehavior) -> (Result<VideoStillCaptureOutcome, String>, PublishedLog) {
    let (services, published) = services();
    let render = ScriptedRender::render(behavior);
    let receiver =
        start_video_still_with_waits(&services, &render, VideoStillFormatChoice::Jpeg, shot(2, 1), TEST_WAITS)
            .expect("запрос видеофото принят рендером");
    let result = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("рабочий поток обязан ответить приложению");
    (result, published)
}

/// Компрессор, запоминающий АДРЕС входных байт: по нему видно, копировало ли приложение кадр по дороге.
struct AddressRecordingJpeg {
    seen_address: Arc<Mutex<Option<usize>>>,
}

impl JpegCompressor for AddressRecordingJpeg {
    fn compress(&self, rgba: &[u8], _width: u32, _height: u32, _quality: u8) -> Result<Vec<u8>, EncodeError> {
        *self.seen_address.lock().expect("замок") = Some(rgba.as_ptr() as usize);
        Ok(vec![1])
    }
}

/// Приложение сжимает JPEG из ТОЙ ЖЕ памяти, которую отдал рендер: владение кадром передано без копии байтов.
/// Скопируй приложение кадр (`to_vec()` на любом шаге) — адрес байт у компрессора не совпал бы с адресом хранилища.
#[test]
fn the_jpeg_compressor_reads_the_very_memory_the_render_handed_over() {
    let storage = Arc::new(OwnedPixels(vec![7; 8]));
    let storage_address = storage.0.as_ptr() as usize;
    let image = Rgba8Image::new(PixelSize { width: 2, height: 1 }, storage).expect("8 байт = 2x1 RGBA");
    let seen_address = Arc::new(Mutex::new(None));
    let (mut services, published) = services();
    services.jpeg = Arc::new(AddressRecordingJpeg {
        seen_address: Arc::clone(&seen_address),
    });
    let render = ScriptedRender::render(RenderBehavior::ServeImage(image));
    let receiver =
        start_video_still_with_waits(&services, &render, VideoStillFormatChoice::Jpeg, shot(2, 1), TEST_WAITS)
            .expect("запрос видеофото принят рендером");
    let outcome = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("рабочий поток ответил")
        .expect("фото сохранено");
    assert_eq!(
        (outcome.kind, outcome.width, outcome.height),
        (VideoStillKind::Jpeg, 2, 1)
    );
    assert_eq!(
        *seen_address.lock().expect("замок"),
        Some(storage_address),
        "байты кадра не копировались между рендером и сжатием"
    );
    assert_eq!(published.lock().expect("замок").len(), 1);
}

/// Ответ рендера для JPEG без пикселей — осознанная ошибка приложения, а не паника и не пустой файл.
#[test]
fn a_jpeg_answer_without_host_pixels_is_a_typed_error_and_publishes_nothing() {
    struct EncoderSurfaceRender;
    impl RenderControl for EncoderSurfaceRender {
        fn adjust(&self, _adjustment: RenderAdjustment) -> ControlDelivery {
            ControlDelivery::Delivered
        }
        fn ui_overlay(&self, _command: render_loop::ui_overlay::UiOverlayCommand) -> ControlDelivery {
            ControlDelivery::Delivered
        }
        fn video_probe(&self, command: VideoProbeCommand) -> ControlDelivery {
            if let VideoProbeCommand::CaptureVideoStill(request) = command {
                let _ = request.responder.send(Ok(VideoStillCaptureResult {
                    kind: VideoStillKind::Jpeg,
                    width: 2,
                    height: 1,
                    pixels: VideoStillPixels::InEncoderSurface,
                    sensor_timestamp_nanos: 5,
                    sequence: 1,
                }));
            }
            ControlDelivery::Delivered
        }
    }
    let (services, published) = services();
    let render: Arc<dyn RenderControl> = Arc::new(EncoderSurfaceRender);
    let receiver =
        start_video_still_with_waits(&services, &render, VideoStillFormatChoice::Jpeg, shot(2, 1), TEST_WAITS)
            .expect("запрос принят");
    let error = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("рабочий поток ответил")
        .expect_err("пикселей нет: ошибка");
    assert!(error.contains("не передал пиксели"), "{error}");
    assert!(published.lock().expect("замок").is_empty());
}

#[test]
fn a_served_jpeg_still_is_compressed_and_published_to_the_media_store() {
    let (result, published) = run_jpeg_still(RenderBehavior::Serve);
    let outcome = result.expect("фото сохранено");
    assert_eq!(
        (outcome.kind, outcome.width, outcome.height),
        (VideoStillKind::Jpeg, 2, 1)
    );
    let published = published.lock().expect("замок");
    assert_eq!(published.len(), 1, "ровно один файл в MediaStore");
    assert_eq!(published[0].0, outcome.uri);
    assert_eq!(
        published[0].1,
        vec![10; 8],
        "в файл ушли байты, сжатые компрессором из кадра рендера"
    );
}

#[test]
fn a_refusal_from_the_render_reaches_the_app_with_its_reason_and_publishes_nothing() {
    let (result, published) = run_jpeg_still(RenderBehavior::Refuse("живой видеокадр ISP ещё не готов"));
    assert_eq!(result.unwrap_err(), "живой видеокадр ISP ещё не готов");
    assert!(published.lock().expect("замок").is_empty());
}

#[test]
fn an_abandoned_request_is_reported_as_abandoned_not_as_a_gpu_timeout() {
    let started = Instant::now();
    let (result, published) = run_jpeg_still(RenderBehavior::Abandon);
    let reason = result.unwrap_err();
    assert_eq!(reason, ABANDONED_WITHOUT_ANSWER);
    assert!(!reason.contains("таймаут"), "{reason}");
    assert!(
        started.elapsed() < TEST_WAITS.gpu_answer,
        "отказ приходит сразу, не по таймауту"
    );
    assert!(published.lock().expect("замок").is_empty());
}

#[test]
fn a_mute_render_ends_in_a_timeout_that_names_the_wait_and_publishes_nothing() {
    let (result, published) = run_jpeg_still(RenderBehavior::StayMute);
    let reason = result.unwrap_err();
    assert!(reason.contains("не ответил"), "{reason}");
    assert!(reason.contains("80 мс"), "причина называет, сколько ждали: {reason}");
    assert!(published.lock().expect("замок").is_empty());
}

#[test]
fn silence_and_a_closed_channel_have_different_explanations() {
    let silence = describe_missing_gpu_answer(mpsc::RecvTimeoutError::Timeout, "HEIF", Duration::from_secs(5));
    let closed = describe_missing_gpu_answer(mpsc::RecvTimeoutError::Disconnected, "HEIF", Duration::from_secs(5));
    assert_ne!(silence, closed);
    assert!(silence.contains("5000 мс"), "{silence}");
    assert!(closed.contains("закрыл канал"), "{closed}");
}

#[test]
fn a_zero_sized_still_is_refused_before_the_render_is_asked() {
    let (services, _published) = services();
    let render = ScriptedRender::render(RenderBehavior::Serve);
    let error = start_video_still_with_waits(&services, &render, VideoStillFormatChoice::Jpeg, shot(0, 1), TEST_WAITS)
        .expect_err("нулевой размер отклоняется сразу");
    assert!(error.contains("нулевым размером"), "{error}");
}

/// Кадр без поворота, запрошенный «сейчас» по настоящим часам.
fn shot(width: u32, height: u32) -> VideoStillShot {
    VideoStillShot {
        width,
        height,
        rotation_degrees: 0,
        requested_at: std::time::Instant::now(),
    }
}
