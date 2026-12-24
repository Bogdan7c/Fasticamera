//! Своя цель кодера без поверхности (`sim-12`): картинка, записанная растром, прямой записью compute или карточкой
//! PiP, выходит байтами NV12/P010, и эти байты совпадают с независимым переводом той же картинки на процессоре;
//! буферы приёмника занимаются, ждутся и переживают отсоединение цели.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение и есть способ сообщить о провале"
)]

mod common;
mod compute_kit_rig;

use std::num::NonZeroU32;
use std::time::Duration;

use ash::vk;
use common::{assert_no_validation_errors, gpu_context_or_skip};
use compute_kit_rig::{MODE_GRADIENT, MODE_QUADRANTS, PatternRig, storage_image};
use gpu_vulkan::compositor::LogicalRect;
use gpu_vulkan::compute::{BindingWrite, WorkgroupCount};
use gpu_vulkan::context::{GpuContext, GpuContextConfig};
use gpu_vulkan::device::DeviceProfile;
use gpu_vulkan::gpu_timing::{GpuTimestamps, TimestampCollect, TimestampStage};
use gpu_vulkan::hardware_buffer_cache::queue_handoff::ConsumerStage;
use gpu_vulkan::kit_test_support::run_one_shot_blocking;
use gpu_vulkan::kit_test_support::yuv_reference::{
    frame_codes, largest_code_difference, reference_codes, rgb_of_picture,
};
use gpu_vulkan::pip_compositor::{PipCardStyle, PipLayerSource};
use gpu_vulkan::source_window::SourceWindow;
use gpu_vulkan::storage_image::{StorageFormatPolicy, StorageImage, StorageImagePreviousUse};
use gpu_vulkan::validation::ValidationMode;
use gpu_vulkan::video_encoder_target::{
    AcquiredEncoderImage, EncoderImageSync, VideoEncoderAcquire, VideoEncoderColorMode, VideoEncoderError,
    VideoEncoderSurfaceTarget, VideoEncoderTargetConfig,
};
use shell_contract::ready_frame::{
    ReadyFrameMatrix, ReadyFrameMemory as _, ReadyFramePixels, ReadyFrameRequest, WhenBuffersAreTaken,
};

/// Ширина не кратна четырём (слова результата пересекают строки), а слов больше строки dispatch (4096).
const EXTENT: vk::Extent2D = vk::Extent2D { width: 130, height: 98 };
const WIDTH: usize = EXTENT.width as usize;

#[derive(Debug, Clone, Copy)]
struct Case {
    mode: VideoEncoderColorMode,
    pixels: ReadyFramePixels,
    matrix: ReadyFrameMatrix,
}

const SDR: Case = Case {
    mode: VideoEncoderColorMode::EightBitSdr,
    pixels: ReadyFramePixels::Nv12,
    matrix: ReadyFrameMatrix::Bt709,
};
const HLG: Case = Case {
    mode: VideoEncoderColorMode::TenBitHlg,
    pixels: ReadyFramePixels::P010,
    matrix: ReadyFrameMatrix::Bt2020NonConstant,
};

fn request(case: Case, buffers: u32, when_taken: WhenBuffersAreTaken) -> ReadyFrameRequest {
    ReadyFrameRequest {
        pixels: case.pixels,
        matrix: case.matrix,
        buffers: NonZeroU32::new(buffers).expect("буферы"),
        when_taken,
    }
}

fn attach(context: &GpuContext, case: Case, request: ReadyFrameRequest) -> VideoEncoderSurfaceTarget {
    VideoEncoderSurfaceTarget::attach_ready_frames(
        context,
        EXTENT,
        case.mode,
        2,
        VideoEncoderTargetConfig::default().with_image_readback(),
        request,
    )
    .expect("своя цель кодера")
}

fn ready(answer: Result<VideoEncoderAcquire, VideoEncoderError>) -> AcquiredEncoderImage {
    match answer.expect("acquire") {
        VideoEncoderAcquire::Ready(image) => image,
        VideoEncoderAcquire::Busy => panic!("картинка занята"),
    }
}

/// Узор в storage-картинке размером с цель. `colors` — четыре цвета четвертей.
struct Source {
    rig: PatternRig,
    image: StorageImage,
}

impl Source {
    fn new(context: &GpuContext, mode: u32, colors: Option<[[f32; 4]; 4]>) -> Self {
        let image = storage_image(
            context,
            EXTENT.width,
            EXTENT.height,
            StorageFormatPolicy::PreferTenBitUnorm,
        );
        let mut rig = PatternRig::new(context, image.format(), mode);
        if let Some(colors) = colors {
            let bytes: Vec<u8> = colors.iter().flatten().flat_map(|value| value.to_ne_bytes()).collect();
            rig.colors.write_bytes(0, &bytes).expect("цвета узора");
        }
        rig.bind(0, &image);
        Self { rig, image }
    }

    fn record(&self, command_buffer: vk::CommandBuffer) -> Result<(), gpu_vulkan::error::GpuError> {
        self.rig.record(
            command_buffer,
            0,
            &self.image,
            StorageImagePreviousUse::NotUsedYet,
            ConsumerStage::Fragment,
        )
    }
}

/// Готовый кадр и картинка кодера, из которой он получен.
struct Delivered {
    lease: gpu_vulkan::video_encoder_target::ReadyFrameLease,
    rgb: Vec<[f32; 3]>,
}

/// Один кадр от записи в картинку до байтов: `write` пишет в картинку, дальше копия, перевод и отдача.
fn deliver_frame(
    context: &GpuContext,
    target: &mut VideoEncoderSurfaceTarget,
    write: impl FnOnce(
        vk::CommandBuffer,
        &mut VideoEncoderSurfaceTarget,
        AcquiredEncoderImage,
    ) -> Result<(), gpu_vulkan::error::GpuError>,
) -> Delivered {
    let acquired = ready(target.acquire_nonblocking(0));
    assert_eq!(
        acquired.sync,
        EncoderImageSync::NoSemaphores,
        "своей картинке семафоры не нужны"
    );
    target.collect_slot(0).expect("слот компоновщика");
    run_one_shot_blocking(context, |command_buffer| {
        write(command_buffer, target, acquired)?;
        target.record_image_readback(command_buffer, acquired)?;
        target.record_ready_frame(command_buffer, acquired)
    })
    .expect("сабмит кадра");
    let picture = target
        .take_image_readback(acquired)
        .expect("копия")
        .expect("байты копии");
    let rgb = rgb_of_picture(&picture.bytes, picture.format).expect("формат картинки");
    let lease = target.deliver_ready_frame(acquired).expect("отдача кадра");
    Delivered { lease, rgb }
}

fn compose(context: &GpuContext, target: &mut VideoEncoderSurfaceTarget, source: &Source) -> Delivered {
    deliver_frame(context, target, |command_buffer, target, acquired| {
        source.record(command_buffer)?;
        target.record_compose(
            command_buffer,
            acquired,
            source.image.sampled_view(),
            SourceWindow::full(EXTENT),
        )
    })
}

/// Байты кадра совпадают с эталоном перевода той же картинки (допуск — один код).
fn assert_converted(delivered: &Delivered, case: Case, what: &str) -> Vec<u16> {
    let bytes = delivered.lease.bytes();
    assert_eq!(
        Some(bytes.len()),
        case.pixels.frame_bytes(EXTENT.width, EXTENT.height),
        "{what}: длина кадра"
    );
    let actual = frame_codes(bytes, case.pixels).expect("младшие биты P010 нулевые");
    let expected = reference_codes(&delivered.rgb, WIDTH, case.pixels, case.matrix);
    let difference = largest_code_difference(&actual, &expected).expect("столько же отсчётов");
    assert!(difference <= 1, "{what}: расхождение с эталоном {difference} кодов");
    actual
}

/// Коды Y, Cb, Cr в точке `(x, y)` (чётные координаты).
fn codes_at(codes: &[u16], x: usize, y: usize) -> [u16; 3] {
    let luma_count = WIDTH * EXTENT.height as usize;
    let chroma = luma_count + (y / 2) * WIDTH + x;
    [codes[y * WIDTH + x], codes[chroma], codes[chroma + 1]]
}

/// Середины четырёх четвертей узора (слева сверху, справа сверху, слева снизу, справа снизу).
const QUADRANTS: [(usize, usize); 4] = [(32, 24), (96, 24), (32, 72), (96, 72)];

#[test]
fn pure_colours_leave_as_the_published_limited_range_codes() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    for (case, expected) in [
        // Красный, зелёный, синий, белый — коды цветных полос BT.709 (8 бит) и BT.2020 (10 бит).
        (SDR, [[63, 102, 240], [173, 42, 26], [32, 240, 118], [235, 128, 128]]),
        (
            HLG,
            [[294, 387, 960], [658, 189, 100], [116, 960, 476], [940, 512, 512]],
        ),
    ] {
        let source = Source::new(&context, MODE_QUADRANTS, None);
        let mut target = attach(&context, case, request(case, 2, WhenBuffersAreTaken::SkipFrame));
        let delivered = compose(&context, &mut target, &source);
        let codes = assert_converted(&delivered, case, "чистые цвета");
        for ((x, y), colour) in QUADRANTS.into_iter().zip(expected) {
            assert_eq!(codes_at(&codes, x, y), colour, "{case:?} в точке ({x}, {y})");
        }
    }
    assert_no_validation_errors(&context);
}

#[test]
fn black_grey_ramp_and_gradient_match_an_independent_conversion() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let grey = |value: f32| [value, value, value, 1.0];
    for case in [SDR, HLG] {
        let greys = Source::new(
            &context,
            MODE_QUADRANTS,
            Some([grey(0.0), grey(0.25), grey(0.75), grey(1.0)]),
        );
        let mut target = attach(&context, case, request(case, 2, WhenBuffersAreTaken::SkipFrame));
        let delivered = compose(&context, &mut target, &greys);
        let codes = assert_converted(&delivered, case, "серая лестница");
        let (black, neutral) = match case.pixels {
            ReadyFramePixels::Nv12 => (16, 128),
            ReadyFramePixels::P010 => (64, 512),
        };
        assert_eq!(codes_at(&codes, 32, 24), [black, neutral, neutral], "чёрное");
        let ladder: Vec<u16> = QUADRANTS.into_iter().map(|(x, y)| codes_at(&codes, x, y)[0]).collect();
        assert!(ladder.is_sorted_by(|a, b| a < b), "лестница растёт: {ladder:?}");

        // Плавный переход: каждый пиксель и каждый отсчёт цвета свои, ошибка в адресации слова или строки видна.
        let gradient = Source::new(&context, MODE_GRADIENT, None);
        let delivered = compose(&context, &mut target, &gradient);
        let codes = assert_converted(&delivered, case, "градиент");
        assert_ne!(codes_at(&codes, 2, 2), codes_at(&codes, 100, 80), "кадр не однотонный");
    }
    assert_no_validation_errors(&context);
}

#[test]
fn direct_compute_write_and_the_card_over_it_reach_the_frame_bytes() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let case = HLG;
    let mut target = attach(&context, case, request(case, 2, WhenBuffersAreTaken::SkipFrame));
    assert!(
        target.info().surface.direct_write.is_available(),
        "своя картинка обязана принимать прямую запись: {:?}",
        target.info().surface.direct_write
    );
    // Узор пишется compute-шейдером ПРЯМО в картинку кодера (10 бит, квалификатор формата совпадает).
    let mut rig = PatternRig::new(
        &context,
        gpu_vulkan::storage_image::StorageImageFormat::A2B10G10R10Unorm,
        MODE_QUADRANTS,
    );
    let green = Source::new(&context, MODE_QUADRANTS, Some([[0.0, 1.0, 0.0, 1.0]; 4]));
    let card = PipCardStyle {
        rect: LogicalRect {
            x: 16,
            y: 12,
            width: 32,
            height: 24,
        },
        corner_radius_px: 0.0,
        border_width_px: 0.0,
        border_color: [0.0; 4],
        shadow_offset_px: [0.0, 0.0],
        shadow_spread_px: 0.0,
        shadow_alpha: 0.0,
    };
    let delivered = deliver_frame(&context, &mut target, |command_buffer, target, acquired| {
        green.record(command_buffer)?;
        let direct = target.direct_write_image(acquired)?;
        rig.statistics.record_clear_for_compute(command_buffer)?;
        rig.pipeline.bind(
            0,
            &[
                BindingWrite {
                    binding: 0,
                    resource: direct.storage_binding(),
                },
                BindingWrite {
                    binding: 1,
                    resource: rig.colors.binding(),
                },
                BindingWrite {
                    binding: 2,
                    resource: rig.statistics.binding(),
                },
            ],
        )?;
        direct.record_prepare_for_compute_write(&context, command_buffer);
        rig.pipeline.record_dispatch(
            command_buffer,
            0,
            &PatternRig::push_constants(EXTENT.width, EXTENT.height),
            WorkgroupCount::covering(EXTENT.width, EXTENT.height, rig.local),
        )?;
        direct.record_finish_compute_write(&context, command_buffer);
        target.record_pip_card_over(
            command_buffer,
            acquired,
            PipLayerSource {
                image: green.image.sampled_view(),
                window: SourceWindow::full(EXTENT),
                blur_radius_px: 0.0,
            },
            card,
        )
    });
    let codes = assert_converted(&delivered, case, "прямая запись с карточкой");
    let green_codes = [658, 189, 100];
    assert_eq!(
        codes_at(&codes, 32, 24),
        green_codes,
        "карточка легла поверх красной четверти"
    );
    assert_eq!(
        codes_at(&codes, 4, 4),
        [294, 387, 960],
        "вокруг карточки — узор прямой записи"
    );
    assert_eq!(codes_at(&codes, 96, 72), [940, 512, 512]);
    assert_no_validation_errors(&context);
}

#[test]
fn held_buffers_make_the_target_busy_and_outlive_it() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let source = Source::new(&context, MODE_QUADRANTS, None);
    let mut target = attach(&context, SDR, request(SDR, 2, WhenBuffersAreTaken::SkipFrame));
    let first = compose(&context, &mut target, &source);
    let second = compose(&context, &mut target, &source);
    assert!(
        matches!(target.acquire_nonblocking(0), Ok(VideoEncoderAcquire::Busy)),
        "все буферы у приёмника"
    );
    let second_bytes = second.lease.bytes().to_vec();
    drop(first.lease);
    let third = compose(&context, &mut target, &source);
    assert_eq!(second.lease.bytes(), second_bytes, "удержанный кадр не переписан");
    // Отсоединение не ждёт приёмника, а его кадры остаются читаемыми.
    target.detach().expect("отсоединение с удержанными кадрами");
    context.wait_idle().expect("простой");
    assert_eq!(second.lease.bytes(), second_bytes);
    assert_eq!(third.lease.bytes(), second_bytes, "тот же узор — те же байты");
    drop((second.lease, third.lease));
    assert_no_validation_errors(&context);
}

#[test]
fn waiting_for_a_buffer_succeeds_when_it_returns_and_fails_for_good_when_it_does_not() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let source = Source::new(&context, MODE_QUADRANTS, None);
    let patient = WhenBuffersAreTaken::WaitAtMost(Duration::from_secs(30));
    let mut target = attach(&context, SDR, request(SDR, 1, patient));
    let held = compose(&context, &mut target, &source).lease;
    let receiver = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(40));
        drop(held);
    });
    // Буфер вернётся с другого потока: acquire дожидается его, а не отвечает «занято».
    drop(compose(&context, &mut target, &source));
    receiver.join().expect("поток приёмника");

    let limit = Duration::from_millis(20);
    let mut target = attach(&context, SDR, request(SDR, 1, WhenBuffersAreTaken::WaitAtMost(limit)));
    let held = compose(&context, &mut target, &source).lease;
    for attempt in ["первый раз", "повторно"] {
        match target.acquire_nonblocking(0) {
            Err(VideoEncoderError::ReadyBuffersTimeout { waited, buffers: 1 }) => assert_eq!(waited, limit),
            other => panic!(
                "{attempt}: ожидалась ошибка приёмника, а не {:?}",
                other.map(|_| "ответ")
            ),
        }
    }
    drop(held);
    assert!(
        target.acquire_nonblocking(0).is_err(),
        "после просроченного ожидания цель сломана до отключения"
    );
    assert_no_validation_errors(&context);
}

#[test]
fn operations_of_the_wrong_kind_or_order_are_refused() {
    let Some(context) = gpu_context_or_skip() else {
        return;
    };
    let mut target = attach(&context, SDR, request(SDR, 2, WhenBuffersAreTaken::SkipFrame));
    let acquired = ready(target.acquire_nonblocking(0));
    assert!(
        target.deliver_ready_frame(acquired).is_err(),
        "без перевода отдавать нечего"
    );
    assert!(
        target.queue_present(acquired, 1, 1).is_err(),
        "у своей картинки нет показа"
    );
    assert!(matches!(
        target.acquire_nonblocking(2),
        Err(VideoEncoderError::InvalidFrameSlot { slot: 2, capacity: 2 })
    ));
    let odd = vk::Extent2D { width: 129, height: 98 };
    assert!(matches!(
        VideoEncoderSurfaceTarget::attach_ready_frames(
            &context,
            odd,
            SDR.mode,
            2,
            VideoEncoderTargetConfig::default(),
            request(SDR, 2, WhenBuffersAreTaken::SkipFrame),
        ),
        Err(VideoEncoderError::ReadyFrameOddExtent { width: 129, height: 98 })
    ));
    target
        .detach()
        .expect("отсоединение с полученной, но не отданной картинкой");
    assert_no_validation_errors(&context);
}

/// Замер цены перевода кадра 4K на этой машине (не проверка): `cargo test -p gpu-vulkan --release
/// --test video_encoder_ready_frames -- --ignored --nocapture cost`.
#[test]
#[ignore = "замер, а не проверка: запускается вручную"]
fn cost_of_converting_a_4k_frame() {
    let config = GpuContextConfig::new(DeviceProfile::Headless, ValidationMode::Disabled);
    let context = GpuContext::new(&config).expect("GPU");
    let extent = vk::Extent2D {
        width: 3840,
        height: 2160,
    };
    for case in [SDR, HLG] {
        let mut target = VideoEncoderSurfaceTarget::attach_ready_frames(
            &context,
            extent,
            case.mode,
            1,
            VideoEncoderTargetConfig::default(),
            request(case, 1, WhenBuffersAreTaken::SkipFrame),
        )
        .expect("цель 4K");
        let mut timestamps = GpuTimestamps::new(&context, 1, &["before", "after"]).expect("метки времени");
        let (mut gpu_ms, mut read_ms) = (Vec::new(), Vec::new());
        let mut copy = Vec::new();
        for _ in 0..30 {
            let acquired = ready(target.acquire_nonblocking(0));
            run_one_shot_blocking(&context, |command_buffer| {
                timestamps.record_reset(command_buffer, 0)?;
                timestamps.record_point(command_buffer, 0, 0, TimestampStage::AllCommandsDone)?;
                target.record_ready_frame(command_buffer, acquired)?;
                timestamps.record_point(command_buffer, 0, 1, TimestampStage::AllCommandsDone)
            })
            .expect("сабмит");
            match timestamps.try_collect(0).expect("метки") {
                TimestampCollect::Ready(spans) => gpu_ms.push(spans.total_ns as f64 / 1.0e6),
                other => panic!("нет меток времени: {other:?}"),
            }
            // То, что делает приёмник: кадр отдан (`accept`) — и все его байты прочитаны в свою память.
            let lease = target.deliver_ready_frame(acquired).expect("кадр");
            let started = std::time::Instant::now();
            copy.clear();
            copy.extend_from_slice(lease.bytes());
            std::hint::black_box(&copy);
            read_ms.push(started.elapsed().as_secs_f64() * 1.0e3);
        }
        gpu_ms.sort_by(f64::total_cmp);
        read_ms.sort_by(f64::total_cmp);
        println!(
            "{:?} 3840x2160, {} байт: перевод GPU медиана {:.2} мс (макс {:.2}), чтение байтов после accept медиана \
             {:.2} мс (макс {:.2})",
            case.pixels,
            copy.len(),
            gpu_ms[gpu_ms.len() / 2],
            gpu_ms[gpu_ms.len() - 1],
            read_ms[read_ms.len() / 2],
            read_ms[read_ms.len() - 1],
        );
    }
}
