//! Подключение цели кодера на ПК (`VK_EXT_headless_surface`, полная validation включая thread safety):
//!
//! * стадии подключения измерены (по ним на телефоне видно, что съело время старта записи);
//! * цель можно построить на служебном потоке и отдать потоку рендера: swapchain и поверхность принадлежат строго
//!   одному потоку в каждый момент (внешняя синхронизация `vkCreateSwapchainKHR`/`vkAcquireNextImageKHR`), и
//!   после передачи цель живая: acquire возвращает картинку, ошибок validation нет.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в тестах падение и есть способ сообщить о провале"
)]

use ash::vk;
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::swapchain::PresentationSurface;
use gpu_vulkan::validation::ValidationMode;
use gpu_vulkan::video_encoder_target::{
    VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderSurfaceTarget, VideoEncoderTargetConfig,
};

const SKIP_ENV: &str = "FASTICAMERA_SKIP_GPU_TESTS";
const EXTENT: vk::Extent2D = vk::Extent2D {
    width: 256,
    height: 144,
};
const FRAME_SLOTS: usize = 3;

fn presentation_context_or_skip() -> Option<GpuContext> {
    let config = GpuContextConfig::new(DeviceProfile::HeadlessPresentation, ValidationMode::FULL);
    match GpuContext::new(&config) {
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

fn attach(context: &GpuContext) -> VideoEncoderSurfaceTarget {
    VideoEncoderSurfaceTarget::attach_with_config(
        context,
        PresentationSurface::Headless,
        EXTENT,
        VideoEncoderColorMode::EightBitSdr,
        FRAME_SLOTS,
        VideoEncoderTargetConfig::default(),
    )
    .map_err(|failure| failure.error)
    .expect("headless VideoEncoderSurfaceTarget::attach")
}

#[test]
fn attach_reports_every_stage_and_the_stages_fit_into_the_total() {
    let Some(context) = presentation_context_or_skip() else {
        return;
    };
    let target = attach(&context);
    let timings = target.info().attach_timings;

    assert!(
        timings.swapchain_create > std::time::Duration::ZERO,
        "создание swapchain измерено: {timings:?}"
    );
    assert!(
        timings.images_and_views > std::time::Duration::ZERO,
        "картинки и представления измерены: {timings:?}"
    );
    assert!(
        timings.compositor > std::time::Duration::ZERO,
        "компоновщик измерен: {timings:?}"
    );
    let stages = timings.surface_create
        + timings.surface_query
        + timings.swapchain_create
        + timings.images_and_views
        + timings.compositor
        + timings.sync_objects
        + timings.pip_compositor;
    assert!(
        stages <= timings.total,
        "стадии не пересекаются: сумма {stages:?} больше общего {:?}",
        timings.total
    );
    drop(target.detach());
}

#[test]
fn a_target_built_on_a_helper_thread_is_usable_after_the_hand_off() {
    let Some(context) = presentation_context_or_skip() else {
        return;
    };
    let builder_context = context.clone();
    let mut target = std::thread::Builder::new()
        .name("test-encoder-attach".to_owned())
        .spawn(move || attach(&builder_context))
        .expect("поток запущен")
        .join()
        .expect("построение цели на служебном потоке не упало");

    // Цель теперь у этого потока: swapchain и семафоры живые, картинка берётся без ошибок.
    match target.acquire_nonblocking(0).expect("acquire после передачи") {
        VideoEncoderAcquire::Ready(image) => {
            assert!(image.image_index < u32::try_from(target.info().image_count).unwrap());
        }
        VideoEncoderAcquire::Busy => panic!("свежая цель не может быть занята"),
    }
    // Картинка взята, но не показана: семафор acquire висит, поэтому разбор через ожидание простоя.
    target.mark_acquire_tainted();
    drop(target.detach());
    context.wait_idle().expect("wait_idle");
    let report = context.validation_report();
    assert_eq!(report.errors, 0, "validation нашла ошибки: {report:?}");
}
