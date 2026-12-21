//! Снимок экрана (`sim-07`, E154) на настоящем драйвере: цель показа без экрана (`VK_EXT_headless_surface`),
//! полная validation (включая синхронизацию). Доказывается результат: снимок — это ровно та картинка, что ушла на
//! показ (каждый пиксель против CPU-эталона тестового паттерна), он разовый и переживает смену размера окна.
//!
//! Только ПК: на телефоне снимка экрана нет по построению.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

use std::time::{Duration, Instant};

use ash::vk;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::swapchain::{
    AcquireOutcome, CaptureArm, ColorDepthPreference, DisplayColorPreference, DisplayTarget, DisplayTargetConfig,
    PresentRequest, PresentationSurface, RecreateOutcome, ScreenImage,
};
use gpu_vulkan::test_pattern::{SurfaceTransform, TestPattern, expected_pixel_with_transform};
use gpu_vulkan::validation::ValidationMode;
use shell_contract::surface::SurfaceSize;

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";
/// Нечётные размеры ловят перепутанные оси и выравнивание строк копии.
const START_SIZE: SurfaceSize = SurfaceSize {
    width_px: 97,
    height_px: 61,
};
const RESIZED: SurfaceSize = SurfaceSize {
    width_px: 64,
    height_px: 131,
};
/// Сколько ждём готовности копии: GPU стенда занят другими тестами, поэтому с запасом, но не вечно.
const CAPTURE_BUDGET: Duration = Duration::from_secs(10);

fn presentation_context_or_skip() -> Option<GpuContext> {
    let config = GpuContextConfig::new(DeviceProfile::HeadlessPresentation, ValidationMode::FULL);
    match GpuContext::new(&config) {
        Ok(context) => Some(context),
        Err(error) if std::env::var(SKIP_ENV).as_deref() == Ok("1") => {
            eprintln!("ПРОПУСК GPU-теста: {error} ({SKIP_ENV}=1)");
            None
        }
        Err(error) => panic!("GPU недоступен: {error}. Установите {SKIP_ENV}=1, чтобы пропустить GPU-тесты осознанно"),
    }
}

/// 8 бит и sRGB: эталон паттерна 8-битный, сравнение тогда точное (без округления 10 → 8 бит).
fn eight_bit_config(size: SurfaceSize) -> DisplayTargetConfig {
    DisplayTargetConfig {
        requested_size: Some(size),
        color_depth: ColorDepthPreference::EightBitOnly,
        display_color: DisplayColorPreference::SrgbOnly,
        ..DisplayTargetConfig::default()
    }
}

fn attach(context: &GpuContext, size: SurfaceSize) -> DisplayTarget {
    DisplayTarget::attach(context, PresentationSurface::Headless, eight_bit_config(size))
        .map_err(|error| error.error)
        .expect("attach на headless-surface")
}

/// Рисует паттерн кадра в цель и показывает; возвращает номер кадра (он же метка паттерна).
fn present_pattern_frame(target: &mut DisplayTarget, pattern: &TestPattern) -> u32 {
    let frame = match target.acquire_frame().expect("acquire_frame") {
        AcquireOutcome::Ready(frame) => frame,
        other => panic!("ожидали Ready, получили {other:?}"),
    };
    let frame_index = frame.frame_index();
    pattern
        .record(
            frame.command_buffer(),
            frame.pattern_target(),
            frame_index,
            frame.transform(),
        )
        .expect("запись паттерна");
    target.present(frame, PresentRequest::default()).expect("present");
    frame_index
}

/// Ждёт снимок опросом (как поток рендера между кадрами), не дольше бюджета.
fn wait_for_capture(target: &mut DisplayTarget) -> ScreenImage {
    let started = Instant::now();
    loop {
        if let Some(result) = target.take_screen_capture() {
            return result.expect("снимок без ошибки");
        }
        assert!(
            started.elapsed() < CAPTURE_BUDGET,
            "снимок не готов за {CAPTURE_BUDGET:?}"
        );
        target.wait_for_submitted_frames().expect("ожидание сабмитов");
    }
}

/// Каждый пиксель снимка равен эталону паттерна кадра `frame`.
fn assert_capture_is_pattern_frame(capture: &ScreenImage, size: SurfaceSize, frame: u32) {
    assert_eq!((capture.width, capture.height), (size.width_px, size.height_px));
    assert_eq!(capture.rgba8.len(), (size.width_px * size.height_px * 4) as usize);
    let extent = vk::Extent2D {
        width: size.width_px,
        height: size.height_px,
    };
    for y in 0..size.height_px {
        for x in 0..size.width_px {
            let expected = expected_pixel_with_transform(x, y, extent, frame, SurfaceTransform::Identity).unwrap();
            let offset = ((y * size.width_px + x) * 4) as usize;
            assert_eq!(
                &capture.rgba8[offset..offset + 4],
                &expected,
                "кадр {frame}, пиксель ({x},{y})"
            );
        }
    }
}

#[test]
fn capture_is_exactly_the_presented_frame_and_only_the_requested_one() {
    let Some(context) = presentation_context_or_skip() else {
        return;
    };
    let mut target = attach(&context, START_SIZE);
    let pattern = TestPattern::new(&context, target.info().unwrap().format).expect("пайплайн паттерна");

    // Кадр без запроса: копии нет, снимок не появляется.
    present_pattern_frame(&mut target, &pattern);
    target.wait_for_submitted_frames().unwrap();
    assert!(
        target.take_screen_capture().is_none(),
        "без запроса снимка быть не должно"
    );

    // Запрос → ближайший показанный кадр. Метка паттерна меняется с кадром, поэтому чужой кадр не совпадёт.
    assert_eq!(
        target.request_screen_capture().expect("запрос снимка"),
        CaptureArm::Armed
    );
    assert_eq!(
        target.request_screen_capture().expect("повторный запрос"),
        CaptureArm::AlreadyPending,
        "повторный запрос до выдачи — тот же снимок"
    );
    let captured_frame = present_pattern_frame(&mut target, &pattern);
    let later_frame = present_pattern_frame(&mut target, &pattern);
    assert_ne!(captured_frame, later_frame);
    let capture = wait_for_capture(&mut target);
    assert_capture_is_pattern_frame(&capture, START_SIZE, captured_frame);

    // Снимок разовый: следующие кадры ничего не копируют.
    present_pattern_frame(&mut target, &pattern);
    target.wait_for_submitted_frames().unwrap();
    assert!(
        target.take_screen_capture().is_none(),
        "второй снимок без второго запроса"
    );

    target.detach().expect("detach");
    drop(pattern);
    context.wait_idle().unwrap();
    assert_eq!(
        context.validation_report().errors,
        0,
        "validation: {:?}",
        context.validation_report()
    );
}

#[test]
fn capture_after_resize_has_the_new_size_of_the_window() {
    let Some(context) = presentation_context_or_skip() else {
        return;
    };
    let mut target = attach(&context, START_SIZE);
    let pattern = TestPattern::new(&context, target.info().unwrap().format).expect("пайплайн паттерна");
    present_pattern_frame(&mut target, &pattern);

    // Окно сменило размер (как при растягивании окна ПК): снимок приходит в новом размере.
    assert!(matches!(
        target.recreate(Some(RESIZED)).expect("recreate"),
        RecreateOutcome::Recreated { .. }
    ));
    assert_eq!(
        target.request_screen_capture().expect("запрос снимка"),
        CaptureArm::Armed
    );
    let frame = present_pattern_frame(&mut target, &pattern);
    let capture = wait_for_capture(&mut target);
    assert_capture_is_pattern_frame(&capture, RESIZED, frame);

    let surface = target.detach().expect("detach");
    assert!(matches!(surface, PresentationSurface::Headless));
    drop(pattern);
    context.wait_idle().unwrap();
    assert_eq!(
        context.validation_report().errors,
        0,
        "validation: {:?}",
        context.validation_report()
    );
}
