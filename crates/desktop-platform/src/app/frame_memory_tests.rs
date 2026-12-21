//! Память кадров и импортёр: настоящий поток кадров отдаёт лизинг, импортёр находит по нему буфер видеокарты.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;
use std::time::Instant;

use camera_contract::capabilities::{LensShading, SensorLevels, VendorProcessingFlags};
use camera_contract::capture_result::SensorTimestamp;
use camera_contract::fixtures::camera_id;
use camera_contract::frame_passport::StreamPassport;
use camera_contract::geometry::{PixelRect, PixelSize, SensorOrientation};
use camera_contract::raw_format::{CfaLayout, MosaicKind, MosaicPattern, RawFormat};
use camera_contract::stream::{FrameRateMechanism, ReadoutAspect, TargetFrameRate};
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::validation::ValidationMode;
use raw_frame_stream::{
    OfferedFrame, ProducerFrame, RawFrameStream, RawFrameStreamConfig, ReleaseFences, ViewfinderPacing, ViewfinderPoll,
};
use shell_contract::sync_fence::GpuWaitFence;

use super::*;

/// Кадр 8×4: строка RAW10 — 10 байт, кадр — 40 байт.
const LAYOUT: FrameMemoryLayout = FrameMemoryLayout {
    width: 8,
    height: 4,
    row_stride_bytes: 10,
    frame_bytes: 40,
};

fn gpu_or_skip() -> Option<GpuContextSlot> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => {
            let slot = GpuContextSlot::default();
            slot.publish(context);
            Some(slot)
        }
        Err(error) if std::env::var("FASTICAMERA_SKIP_GPU_TESTS").as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК: GPU недоступен: {error}");
            None
        }
        Err(error) => panic!("GPU не поднялся: {error}"),
    }
}

/// Кадр производителя над ручкой буфера настольной сборки.
struct TestFrame(NonNull<c_void>);

// SAFETY: адрес — непрозрачная ручка, по нему никто не читает.
unsafe impl Send for TestFrame {}

// SAFETY: ручка остаётся той же всю жизнь кадра; импортёр ПК её не разыменовывает.
unsafe impl ProducerFrame for TestFrame {
    fn hardware_buffer(&self) -> BorrowedHardwareBuffer<'_> {
        // SAFETY: см. `unsafe impl`.
        unsafe { BorrowedHardwareBuffer::from_raw(self.0) }
    }

    fn return_to_producer(self: Box<Self>, _release: ReleaseFences) {}
}

fn passport(raw_format: RawFormat, width: u32, height: u32) -> StreamPassport {
    let size = PixelSize::new(width, height);
    StreamPassport {
        camera: camera_id("2"),
        raw_format,
        buffer_size: size,
        readout: ReadoutAspect::FourByThree,
        valid_area: PixelRect { left: 0, top: 0, size },
        sensor_area: camera_contract::lens_shading::ValidAreaOnSensor::whole_active_array(size),
        lens_shading: camera_contract::lens_shading::LensShadingCalibrationState::NotCalibrated(
            camera_contract::lens_shading::NotCalibratedReason::NoCalibrationForCamera,
        ),
        mosaic: MosaicPattern {
            kind: MosaicKind::Bayer,
            layout: CfaLayout::Bggr,
        },
        static_levels: SensorLevels {
            black_level_pattern: [64; 4],
            white_level: 1023,
        },
        vendor_processing: VendorProcessingFlags {
            lens_shading: LensShading::AppliedByVendor,
        },
        sensor_orientation: SensorOrientation::Degrees90,
        frame_rate: TargetFrameRate::new(30).expect("30 к/с допустимы"),
        frame_rate_mechanism: FrameRateMechanism::HalDefault,
        color_calibration: Vec::new(),
    }
}

/// Проводит буфер через настоящий поток кадров и возвращает лизинг видоискателя.
fn lease_of(buffer: &dyn FrameBuffer, passport: StreamPassport) -> (RawFrameStream, RawFrameLease) {
    // Буфер с запасом не отдал бы одинокий кадр: тесту нужен кадр сразу.
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: ViewfinderPacing::LatestWins,
        ..RawFrameStreamConfig::default()
    });
    let producer = stream.producer();
    let epoch = producer.begin_stream(Arc::new(passport)).epoch;
    let timestamp = SensorTimestamp::from_nanos(1_000);
    let now = Instant::now();
    producer.offer_frame(
        epoch,
        OfferedFrame {
            sensor_timestamp: timestamp,
            acquire_fence: GpuWaitFence::already_signaled(),
            frame: Box::new(TestFrame(buffer.handle().as_ptr())),
        },
        now,
    );
    let details = camera_contract::frame_passport::FrameCaptureDetails {
        result: camera_contract::capture_result::CaptureResultMeta {
            frame_number: camera_contract::capture_result::FrameNumber(1),
            sensor_timestamp: Some(timestamp),
            exposure_time: None,
            sensitivity_iso: Some(100),
            reported_frame_duration: None,
            rolling_shutter_skew: None,
            three_a: camera_contract::three_a::ThreeAResultState::unreported(
                camera_contract::three_a::RequestOrigin::Repeating,
            ),
        },
        color: camera_contract::frame_passport::CaptureColorHints::default(),
    };
    producer.offer_capture_result(epoch, details, now);
    let ViewfinderPoll::NewFrame(lease) = stream.viewfinder().poll_for_vsync(now) else {
        panic!("видоискатель не получил кадр");
    };
    (stream, lease)
}

/// Байты выделения (после того как владелец его отпустил).
fn parked_bytes(allocation: &FrameAllocation) -> Vec<u8> {
    let parked = allocation.parked.lock().expect("замок памяти");
    let buffer = parked.as_ref().expect("память переехала в выделение");
    buffer.read_bytes(0, LAYOUT.frame_bytes).expect("память жива")
}

#[test]
fn imported_frame_keeps_its_memory_until_the_gpu_is_done_with_it() {
    let Some(context) = gpu_or_skip() else { return };
    let registry = FrameRegistry::default();
    let memory = GpuFrameMemory::new(context, registry.clone());
    let mut buffer = memory.allocate(LAYOUT).expect("буфер кадра");
    assert_eq!(buffer.bytes_mut().len(), LAYOUT.frame_bytes);
    let pattern: Vec<u8> = (0..40).collect();
    buffer.bytes_mut().copy_from_slice(&pattern);
    buffer.commit().expect("кадр записан");

    let (_stream, lease) = lease_of(buffer.as_ref(), passport(RawFormat::Raw10, 8, 4));
    let mut importer = PackedRawImporter::new(registry.clone());
    let source = importer.import_frame(&lease, SubmissionSerial(7)).expect("импорт");
    let MosaicSource::PackedRaw10 {
        size_bytes,
        row_stride_bytes,
        width,
        height,
        ..
    } = source
    else {
        panic!("шейдер получает упакованный RAW10, а не {source:?}");
    };
    assert_eq!((size_bytes, row_stride_bytes, width, height), (40, 10, 8, 4));
    assert_eq!(importer.imports_alive(), 1);

    let address = buffer.handle().as_ptr().as_ptr() as usize;
    let watched = Arc::downgrade(&registry.find(address).expect("буфер в реестре"));
    // Владелец уничтожил буфер, а сабмит 7 ещё читает его: память обязана жить и хранить тот же кадр.
    drop(buffer);
    assert!(registry.find(address).is_none(), "уничтоженный буфер из реестра ушёл");
    let alive = watched.upgrade().expect("импортёр держит память");
    assert_eq!(parked_bytes(&alive), pattern);
    drop(alive);

    importer.retire_completed(SubmissionSerial(6));
    assert!(watched.upgrade().is_some(), "сабмит 7 ещё не завершён");
    importer.retire_completed(SubmissionSerial(7));
    assert_eq!(importer.imports_alive(), 0);
    assert!(watched.upgrade().is_none(), "после сабмита память освобождена");
    lease.release_unused();
}

#[test]
fn a_frame_without_a_desktop_buffer_or_with_another_layout_is_refused_by_name() {
    let Some(context) = gpu_or_skip() else { return };
    let registry = FrameRegistry::default();
    let memory = GpuFrameMemory::new(context, registry.clone());
    let buffer = memory.allocate(LAYOUT).expect("буфер кадра");
    let mut importer = PackedRawImporter::new(registry.clone());

    // Паспорт другой ширины: читать этот буфер как 12×4 значило бы читать чужие строки.
    let (_stream, lease) = lease_of(buffer.as_ref(), passport(RawFormat::Raw10, 12, 4));
    let refused = importer.import_frame(&lease, SubmissionSerial(1));
    assert!(matches!(refused, Err(CameraImportError::Layout(_))), "{refused:?}");
    assert_eq!(importer.imports_alive(), 0);
    lease.release_unused();

    // Кадр, чей буфер реестру неизвестен.
    let mut unknown = PackedRawImporter::new(FrameRegistry::default());
    let (_stream, lease) = lease_of(buffer.as_ref(), passport(RawFormat::Raw10, 8, 4));
    let refused = unknown.import_frame(&lease, SubmissionSerial(1));
    assert!(matches!(refused, Err(CameraImportError::Platform(_))), "{refused:?}");
    lease.release_unused();
}

#[test]
fn memory_without_a_gpu_and_impossible_layouts_say_why() {
    let slot = GpuContextSlot::default();
    let memory = GpuFrameMemory::new(slot.clone(), FrameRegistry::default());
    let before_display = memory.allocate(LAYOUT).err().expect("показа ещё нет");
    assert!(
        before_display.to_string().contains("показ ещё не открыт"),
        "{before_display}"
    );

    slot.fail("нет устройства".to_owned());
    let failed = memory.allocate(LAYOUT).err().expect("видеокарта не поднялась");
    assert!(failed.to_string().contains("нет устройства"), "{failed}");
    assert_eq!(slot.failure().as_deref(), Some("нет устройства"));

    let narrow_stride = FrameMemoryLayout {
        row_stride_bytes: 8,
        ..LAYOUT
    };
    let refused = memory.allocate(narrow_stride).err().expect("строка короче ширины");
    assert!(
        matches!(refused, FrameMemoryError::AllocationFailed { .. }),
        "{refused}"
    );
}
