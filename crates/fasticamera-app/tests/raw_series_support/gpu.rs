//! GPU-часть сквозного теста: кадр (байты + паспорт) → предпросмотр мозаики на настоящем GPU → картинка.
//!
//! Параметры предпросмотра выводятся из паспорта ЗДЕСЬ, независимо на двух сторонах сравнения (записанный паспорт
//! и исходный): так проверяется и круг «паспорт → файл → паспорт», а не только байты.

#![allow(dead_code, clippy::expect_used, clippy::unwrap_used, clippy::panic)]

use camera_contract::frame_passport::{FrameCaptureMeta, StreamPassport};
use camera_contract::raw_format::CfaLayout;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::offscreen::{OffscreenTarget, Rgba8Image};
use gpu_vulkan::raw_mosaic_preview::{
    CfaOrder, FrameHandoff, MosaicPreviewParams, PreviewFrame, QuarterTurns, RawMosaicPreview, ValidArea,
};
use gpu_vulkan::saturation::HostRawFrame;
use gpu_vulkan::test_pattern::SurfaceTransform;
use gpu_vulkan::validation::ValidationMode;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";

/// Контекст `Headless` с полной validation или `None` при осознанном пропуске (как у соседних GPU-тестов).
pub fn gpu_context_or_skip() -> Option<GpuContext> {
    match GpuContext::new(&GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::FULL)) {
        Ok(context) => Some(context),
        Err(error) => {
            if std::env::var(SKIP_ENV).as_deref() == Ok("1") {
                eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
                None
            } else {
                panic!("GPU недоступен: {error}. Установите {SKIP_ENV}=1, чтобы пропустить GPU-тесты осознанно");
            }
        }
    }
}

/// Параметры предпросмотра по паспорту потока и (необязательным) динамическим уровням кадра.
pub fn params_of(stream: &StreamPassport, capture: &FrameCaptureMeta) -> MosaicPreviewParams {
    let cfa = match stream.mosaic.layout {
        CfaLayout::Rggb => CfaOrder::Rggb,
        CfaLayout::Grbg => CfaOrder::Grbg,
        CfaLayout::Gbrg => CfaOrder::Gbrg,
        CfaLayout::Bggr => CfaOrder::Bggr,
        other => panic!("тестовый паспорт с неподдержанной раскладкой {other:?}"),
    };
    let dynamic_white = match capture {
        FrameCaptureMeta::Paired(details) => details.color.dynamic_white_level,
        FrameCaptureMeta::Missing { .. } => None,
    };
    MosaicPreviewParams {
        valid_area: ValidArea {
            left: stream.valid_area.left,
            top: stream.valid_area.top,
            width: stream.valid_area.size.width,
            height: stream.valid_area.size.height,
        },
        cfa,
        black_levels: stream.static_levels.black_level_pattern,
        white_level: dynamic_white.unwrap_or(stream.static_levels.white_level),
        sensor_rotation: QuarterTurns::from_count(stream.sensor_orientation.quarter_turns_clockwise())
            .expect("четверти оборота"),
    }
}

/// Кадр → картинка: байты в буфер Vulkan, предпросмотр мозаики с параметрами паспорта, readback.
pub fn render_frame(
    context: &GpuContext,
    width: u32,
    height: u32,
    row_stride_bytes: u32,
    bytes: &[u8],
    params: &MosaicPreviewParams,
) -> Rgba8Image {
    let frame = HostRawFrame::new(context, width, height, row_stride_bytes, bytes).expect("буфер кадра");
    let source = frame.source();
    let mut preview = RawMosaicPreview::new(context, OffscreenTarget::FORMAT, 2).expect("пайплайны предпросмотра");
    let mut target = OffscreenTarget::new(context, width, height).expect("цель");
    target
        .render(|command_buffer, attachment| {
            let preview_frame = PreviewFrame {
                source: &source,
                params,
                transform: SurfaceTransform::Identity,
                frame_slot: 0,
                handoff: FrameHandoff::first_read(),
            };
            preview.record(command_buffer, attachment, &preview_frame)
        })
        .expect("рендер предпросмотра");
    target.readback().expect("readback")
}

/// Все пиксели картинки подряд.
pub fn pixels_of(image: &Rgba8Image) -> Vec<[u8; 4]> {
    (0..image.height)
        .flat_map(|y| (0..image.width).map(move |x| (x, y)))
        .map(|(x, y)| image.pixel(x, y).expect("пиксель внутри картинки"))
        .collect()
}

/// Конец GPU-теста: GPU простаивает, validation не нашла ошибок.
pub fn assert_clean(context: &GpuContext) {
    context.wait_idle().expect("wait_idle в конце теста");
    let report = context.validation_report();
    assert_eq!(report.errors, 0, "validation нашла ошибки: {report:?}");
}
