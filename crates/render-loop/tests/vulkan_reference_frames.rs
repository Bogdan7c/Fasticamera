//! Кадры-эталоны (FR124) на настоящем `VulkanDisplayBackend` (RADV, headless), шагами видео БЕЗ кодера, как во
//! время RAW-сцены:
//!
//! * эталон — байт в байт картинка цепочки того кадра, ключ которого он несёт;
//! * по расписанию телефона эталоны берутся с кадра границы сцены раз в период;
//! * закрытая заявка не копирует ничего;
//! * занятый приёмный буфер — пропуск без ожидания: шаги идут дальше, пропуск назван.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod lens_flip_rig;
mod live_orientation_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use camera_contract::geometry::SensorOrientation;
use lens_flip_rig::{
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, passport_for, render_config, timing_at,
};
use live_orientation_rig::{Bench, FRAME_STEP_NS};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::reference_frames::{
    ReferenceChooser, ReferenceExchange, ReferenceImage, ReferenceKey, ReferencePixelFormat, ReferencePixels,
    ReferenceRequest, ReferenceSelection, ReferenceSink, ReferenceSkip, ReferenceTransfer, SharedReferenceExchange,
};
use render_loop::viewfinder::{VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome};
use render_loop::vulkan_backend::VulkanDisplayBackend;
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{RenderWithVideoSteps, arm, arm_spec};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{assert_presented_or_skipped, held_white, stand_backend_config};

/// Что получил приёмник эталонов.
#[derive(Default)]
struct Received {
    started: Vec<ReferenceKey>,
    frames: Vec<(ReferenceImage, Vec<u8>)>,
    skipped: Vec<(ReferenceKey, ReferenceSkip)>,
    /// Удерживаемые пиксели: пока они здесь, их буфер занят.
    held: Vec<ReferencePixels>,
}

#[derive(Default)]
struct CollectingSink {
    received: Mutex<Received>,
    keep_buffers: bool,
}

impl CollectingSink {
    fn received(&self) -> std::sync::MutexGuard<'_, Received> {
        self.received.lock().expect("замок приёмника")
    }
}

impl ReferenceSink for CollectingSink {
    fn copy_started(&self, key: ReferenceKey) {
        self.received().started.push(key);
    }

    fn deliver(&self, image: ReferenceImage, pixels: ReferencePixels) {
        let bytes = pixels.read().expect("пиксели читаются после fence");
        let mut received = self.received();
        received.frames.push((image, bytes));
        if self.keep_buffers {
            received.held.push(pixels);
        }
    }

    fn skipped(&self, key: ReferenceKey, reason: ReferenceSkip) {
        self.received().skipped.push((key, reason));
    }
}

/// Берёт каждый кадр.
struct EveryFrame;

impl ReferenceChooser for EveryFrame {
    fn wants(&self, _sensor_ns: i64) -> bool {
        true
    }
}

fn open(exchange: &SharedReferenceExchange, selection: ReferenceSelection, buffers: usize, sink: &Arc<CollectingSink>) {
    exchange.open(ReferenceRequest {
        selection,
        buffers: NonZeroUsize::new(buffers).expect("буферов больше нуля"),
        sink: Arc::clone(sink) as Arc<dyn ReferenceSink>,
    });
}

/// Стенд видеопути с обменом эталонов: взведён без кодера.
fn bench(exchange: &SharedReferenceExchange) -> Option<Bench> {
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let config = stand_backend_config(&render_config())
        .expect("конфиг бэкенда")
        .with_reference_frames(Arc::clone(exchange));
    let backend = VulkanDisplayBackend::new_headless_camera_preview(
        config,
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(BullseyeImporter::new(context.clone())))),
        held_white(MANUAL_KELVIN),
    );
    let backend = match backend {
        Ok(backend) => backend,
        Err(error) => {
            assert_eq!(
                std::env::var("FASTICAMERA_SKIP_GPU_TESTS").as_deref(),
                Ok("1"),
                "GPU недоступен: {error}"
            );
            return None;
        }
    };
    let motion = denoise_rig::FakeMotionSource::new(true);
    let mut backend = backend.with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
    let journal = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&journal, 10), DISPLAY_SIZE)
        .expect("surface");
    let passport = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let epoch = stream.producer().begin_stream(passport).epoch;
    let mut bench = Bench {
        backend,
        stream,
        epoch,
        returned: Arc::new(Returned::default()),
        journal,
        motion,
        frame_index: 0,
        sequence: 1,
        now_ns: GRAY_TS,
    };
    arm(
        &mut bench.backend,
        arm_spec(
            ENCODER_EXTENT,
            VideoProbeColorMode::Sdr8,
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        ),
    );
    Some(bench)
}

/// Один кадр камеры, затем проход без нового кадра после простоя GPU: он забирает итоги шага, не трогая картинку.
fn step_and_collect(bench: &mut Bench) {
    bench.drive(1);
    bench.backend.context().wait_idle().expect("GPU простаивает");
    assert_presented_or_skipped(
        bench
            .backend
            .render_with_video_steps(timing_at(bench.frame_index, bench.now_ns)),
    );
    bench.frame_index += 1;
}

/// Метка сенсора кадра потока `sequence` (так их нумерует и датирует стенд).
fn sensor_ns_of(sequence: u64) -> i64 {
    GRAY_TS + (i64::try_from(sequence).expect("номер") + 1) * FRAME_STEP_NS
}

#[test]
fn a_reference_is_the_chain_picture_of_its_frame_byte_for_byte() {
    let exchange = ReferenceExchange::shared();
    let sink = Arc::new(CollectingSink::default());
    open(&exchange, ReferenceSelection::Chosen(Arc::new(EveryFrame)), 2, &sink);
    let Some(mut bench) = bench(&exchange) else {
        return;
    };
    for _ in 0..5 {
        step_and_collect(&mut bench);
    }
    let picture = bench
        .backend
        .read_video_output_image()
        .expect("чтение картинки")
        .expect("картинка выхода цепочки");
    bench.finish();

    let received = sink.received();
    assert!(received.skipped.is_empty(), "{:?}", received.skipped);
    let keys: Vec<ReferenceKey> = received.frames.iter().map(|(image, _)| image.key).collect();
    assert_eq!(received.started, keys, "о каждой копии приёмник знает до её выдачи");
    let expected: Vec<ReferenceKey> = (0..5)
        .map(|sequence| ReferenceKey {
            sequence,
            sensor_ns: sensor_ns_of(sequence),
        })
        .collect();
    assert_eq!(keys, expected, "по эталону на каждый кадр, с его ключом");

    let (image, bytes) = received.frames.last().expect("эталоны есть");
    assert_eq!(
        (image.width, image.height),
        (ENCODER_EXTENT.width, ENCODER_EXTENT.height)
    );
    assert_eq!((picture.width, picture.height), (image.width, image.height));
    assert_eq!(image.format, ReferencePixelFormat::A2b10g10r10Unorm);
    assert_eq!(image.color.transfer, ReferenceTransfer::Sdr);
    assert_eq!(bytes.len(), picture.pixels.len() * 4);
    for (index, (word, pixel)) in bytes.chunks_exact(4).zip(&picture.pixels).enumerate() {
        let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
        for (channel, shown) in pixel.iter().take(3).enumerate() {
            let code = (word >> (10 * channel)) & 1023;
            assert!(
                (code as f32 / 1023.0 - shown).abs() < 1e-6,
                "пиксель {index}, канал {channel}: в эталоне {code}, в картинке {shown}"
            );
        }
    }
    let lit = picture
        .pixels
        .iter()
        .filter(|pixel| pixel[0] + pixel[1] + pixel[2] > 0.02)
        .count();
    assert!(lit > picture.pixels.len() / 2, "картинка не пустая");
    assert_ne!(
        &received.frames[0].1, bytes,
        "у разных кадров разные картинки (шум стенда)"
    );
}

#[test]
fn a_scene_takes_references_from_the_boundary_frame_once_per_period() {
    const PERIOD_FRAMES: u64 = 3;
    let exchange = ReferenceExchange::shared();
    let sink = Arc::new(CollectingSink::default());
    let period = Duration::from_nanos(u64::try_from(FRAME_STEP_NS).expect("шаг") * PERIOD_FRAMES);
    open(
        &exchange,
        ReferenceSelection::EveryPeriodFromSceneStart { period },
        2,
        &sink,
    );
    let Some(mut bench) = bench(&exchange) else {
        return;
    };
    for _ in 0..3 {
        step_and_collect(&mut bench);
    }
    assert!(sink.received().frames.is_empty(), "до границы сцены эталонов нет");
    let boundary = u64::try_from(bench.sequence).expect("номер") - 1 + 2;
    let armed = bench.command(VideoProbeCommand::SceneBoundary {
        request: render_loop::viewfinder::SceneRequestId(1),
        from_sequence: boundary,
    });
    assert!(
        matches!(armed, VideoProbeCommandOutcome::SceneBoundaryArmed { .. }),
        "{armed:?}"
    );
    // Кадр до границы, затем семь кадров сцены.
    for _ in 0..2 + 7 {
        step_and_collect(&mut bench);
    }
    bench.finish();

    let received = sink.received();
    assert!(received.skipped.is_empty(), "{:?}", received.skipped);
    let sequences: Vec<u64> = received.frames.iter().map(|(image, _)| image.key.sequence).collect();
    assert_eq!(
        sequences,
        vec![boundary, boundary + PERIOD_FRAMES, boundary + 2 * PERIOD_FRAMES]
    );
}

#[test]
fn a_closed_request_copies_nothing() {
    let exchange = ReferenceExchange::shared();
    let sink = Arc::new(CollectingSink::default());
    let Some(mut bench) = bench(&exchange) else {
        return;
    };
    open(&exchange, ReferenceSelection::Chosen(Arc::new(EveryFrame)), 2, &sink);
    step_and_collect(&mut bench);
    exchange.close();
    for _ in 0..4 {
        step_and_collect(&mut bench);
    }
    bench.finish();
    let received = sink.received();
    assert_eq!(received.frames.len(), 1, "после закрытия копий нет");
    assert!(received.skipped.is_empty(), "и пропусками они не считаются");
}

#[test]
fn a_busy_buffer_skips_the_reference_without_waiting_and_is_reused_once_released() {
    let exchange = ReferenceExchange::shared();
    let sink = Arc::new(CollectingSink {
        keep_buffers: true,
        ..CollectingSink::default()
    });
    open(&exchange, ReferenceSelection::Chosen(Arc::new(EveryFrame)), 1, &sink);
    let Some(mut bench) = bench(&exchange) else {
        return;
    };
    for _ in 0..4 {
        step_and_collect(&mut bench);
    }
    {
        let received = sink.received();
        assert_eq!(received.frames.len(), 1, "единственный буфер занят приёмником");
        let skipped: Vec<u64> = received.skipped.iter().map(|(key, _)| key.sequence).collect();
        assert_eq!(skipped, vec![1, 2, 3]);
        assert!(
            received
                .skipped
                .iter()
                .all(|(_, reason)| *reason == ReferenceSkip::BuffersBusy)
        );
    }
    sink.received().held.clear();
    step_and_collect(&mut bench);
    bench.finish();
    let received = sink.received();
    let sequences: Vec<u64> = received.frames.iter().map(|(image, _)| image.key.sequence).collect();
    assert_eq!(sequences, vec![0, 4]);
}

#[test]
fn a_due_reference_without_a_chain_picture_is_a_named_skip() {
    let exchange = ReferenceExchange::shared();
    let sink = Arc::new(CollectingSink::default());
    let Some(mut bench) = bench(&exchange) else {
        return;
    };
    // Прежний путь растяжения: единой цепочки, а значит и картинки для эталона, нет.
    video_path_rig::disarm_and_settle(&mut bench.backend);
    rearm(&mut bench, VideoProbeChainMode::LegacyViewfinderUpscale);
    open(&exchange, ReferenceSelection::Chosen(Arc::new(EveryFrame)), 2, &sink);
    for _ in 0..3 {
        step_and_collect(&mut bench);
    }
    bench.finish();
    let received = sink.received();
    assert!(received.frames.is_empty());
    assert_eq!(received.skipped.len(), 3, "каждый наставший срок назван");
    assert!(
        received
            .skipped
            .iter()
            .all(|(_, reason)| *reason == ReferenceSkip::NoPicture),
        "{:?}",
        received.skipped
    );
}

fn rearm(bench: &mut Bench, chain: VideoProbeChainMode) {
    let spec = arm_spec(ENCODER_EXTENT, VideoProbeColorMode::Sdr8, VideoFps::Fps60, chain);
    arm(&mut bench.backend, spec);
}

/// Тики показа без новых кадров камеры, то есть без шагов видео.
fn idle_ticks(bench: &mut Bench) {
    for _ in 0..4 {
        bench.backend.context().wait_idle().expect("GPU простаивает");
        assert_presented_or_skipped(
            bench
                .backend
                .render_with_video_steps(timing_at(bench.frame_index, bench.now_ns)),
        );
        bench.frame_index += 1;
    }
}

#[test]
fn reference_buffers_are_freed_without_a_single_video_step_after_disarm_or_close() {
    let exchange = ReferenceExchange::shared();
    let sink = Arc::new(CollectingSink::default());
    let Some(mut bench) = bench(&exchange) else {
        return;
    };
    open(&exchange, ReferenceSelection::Chosen(Arc::new(EveryFrame)), 2, &sink);
    step_and_collect(&mut bench);
    let held = bench.backend.reference_buffer_bytes().expect("сессия камеры");
    assert!(held > 0, "на шаге буферы выделены");

    // Заявка закрыта, шагов больше нет: отпускает тик показа.
    exchange.close();
    idle_ticks(&mut bench);
    assert_eq!(bench.backend.reference_buffer_bytes(), Some(0));

    // Заявка открыта, но видеопуть снят: картинок не будет — память тоже не висит.
    open(&exchange, ReferenceSelection::Chosen(Arc::new(EveryFrame)), 2, &sink);
    step_and_collect(&mut bench);
    assert_eq!(bench.backend.reference_buffer_bytes(), Some(held));
    // Только пробуждения потока: ни шагов видео, ни тиков показа.
    video_path_rig::disarm_and_settle(&mut bench.backend);
    assert_eq!(bench.backend.reference_buffer_bytes(), Some(0));
    // Стенд при разборе снимает взвод сам — ему есть что снимать.
    rearm(&mut bench, VideoProbeChainMode::UnifiedVideoIsp);
    bench.finish();
}

#[test]
fn a_session_recreated_in_the_middle_of_a_scene_keeps_taking_references() {
    const PERIOD_FRAMES: u64 = 3;
    let period = Duration::from_nanos(u64::try_from(FRAME_STEP_NS).expect("шаг") * PERIOD_FRAMES);
    let exchange = ReferenceExchange::shared();
    let sink = Arc::new(CollectingSink::default());
    open(
        &exchange,
        ReferenceSelection::EveryPeriodFromSceneStart { period },
        2,
        &sink,
    );
    let Some(mut bench) = bench(&exchange) else {
        return;
    };
    let boundary = u64::try_from(bench.sequence).expect("номер") - 1 + 2;
    let armed = bench.command(VideoProbeCommand::SceneBoundary {
        request: render_loop::viewfinder::SceneRequestId(1),
        from_sequence: boundary,
    });
    assert!(
        matches!(armed, VideoProbeCommandOutcome::SceneBoundaryArmed { .. }),
        "{armed:?}"
    );
    for _ in 0..4 {
        step_and_collect(&mut bench);
    }
    let before = sink.received().frames.len();
    assert!(before > 0, "до пересоздания эталоны шли");

    // Новая сессия рендера не видела границы сцены: сроки она берёт из обмена.
    bench.backend.detach();
    let journal = Arc::new(Journal::default());
    bench
        .backend
        .attach(fake_surface(&journal, 11), DISPLAY_SIZE)
        .expect("surface");
    for _ in 0..2 * PERIOD_FRAMES + 1 {
        step_and_collect(&mut bench);
    }
    bench.finish();
    let received = sink.received();
    assert!(received.skipped.is_empty(), "{:?}", received.skipped);
    assert!(
        received.frames.len() >= before + 2,
        "после пересоздания эталоны не пропали: {} до, {} всего",
        before,
        received.frames.len()
    );
}
