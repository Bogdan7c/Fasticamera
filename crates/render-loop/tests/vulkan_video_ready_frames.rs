//! Готовые кадры записи приёмнику на ПК (`sim-12`) на настоящем `VulkanDisplayBackend` (RADV): продуктовая цепочка
//! записывает видео, приёмника называет окно поверхности кодера, и кадры приходят в него байтами NV12/P010.
//!
//! Проверяется результат: кадры по порядку и без пропусков, байты равны независимому переводу той же картинки кодера
//! (полученной через суммы кадров), занятые буферы дают потерю в счётчиках и журнале или ожидание, удержанный кадр
//! переживает отключение, пауза, карточка PiP и прямая запись работают на своих картинках, без приёмника всё по-старому.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod dual_cam_rig;
mod lens_flip_rig;
#[path = "flight_journal_rig/probe.rs"]
mod probe;
mod ready_frames_rig;
mod support;
mod video_path_rig;
use video_path_rig::RenderWithVideoSteps as _;
mod viewfinder_rig;
mod vulkan_support;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Duration;

use ash::vk;
use dual_cam_rig::pair_stand::{DualRig, rear_plus_front, spec_30};
use gpu_vulkan::kit_test_support::yuv_reference::{
    frame_codes, largest_code_difference, reference_codes, rgb_of_picture,
};
use ready_frames_rig::{Keeping, Pictures, Receiver, Taken, encoder_surface};
use render_loop::backend::DisplayBackend;
use render_loop::config::{
    DisplayColorConfig, EncoderWritePolicy, RenderLoopConfig, VideoPathAbConfig, ViewfinderConfig, WhiteBalanceConfig,
};
use render_loop::viewfinder::{
    PausedOffset, RecordBoundary, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand,
    VideoProbeCommandOutcome, VideoProbeSinkDiagnostics, VideoProbeTargetExtent,
};
use render_loop::vulkan_backend::{ReadyPicture, SumPixelFormat, VideoFrameSum, VulkanDisplayBackend};
use shell_contract::ready_frame::{ReadyFrameMatrix, ReadyFramePixels, ReadyFrameRequest, WhenBuffersAreTaken};
use shell_contract::surface::{NativeSurface, PresentedFrame};
use video_contract::VideoFps;
use video_path_rig::{arm, arm_spec, attach_encoder_surface, stop_and_disarm};
use viewfinder_rig::{CellValues, ViewfinderBench, frame_timestamp, neutral_gray, offer, timing};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
const FRAMES: usize = 12;
const WAKE_SPACING: Duration = Duration::from_millis(2);

// ---------------------------------------------------------------------------------------------------------------------
// Сценарий записи

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Colour {
    Sdr,
    Hlg,
}

impl Colour {
    fn mode(self) -> VideoProbeColorMode {
        match self {
            Self::Sdr => VideoProbeColorMode::Sdr8,
            Self::Hlg => VideoProbeColorMode::Hlg10,
        }
    }

    fn layout(self) -> (ReadyFramePixels, ReadyFrameMatrix) {
        match self {
            Self::Sdr => (ReadyFramePixels::Nv12, ReadyFrameMatrix::Bt709),
            Self::Hlg => (ReadyFramePixels::P010, ReadyFrameMatrix::Bt2020NonConstant),
        }
    }

    fn request(self, buffers: u32, when_taken: WhenBuffersAreTaken) -> ReadyFrameRequest {
        let (pixels, matrix) = self.layout();
        ReadyFrameRequest {
            pixels,
            matrix,
            buffers: NonZeroU32::new(buffers).expect("буферы"),
            when_taken,
        }
    }

    fn spec(self) -> VideoArmSpec {
        arm_spec(
            ENCODER_EXTENT,
            self.mode(),
            VideoFps::Fps60,
            VideoProbeChainMode::UnifiedVideoIsp,
        )
    }
}

fn config(write: EncoderWritePolicy) -> RenderLoopConfig {
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: WhiteBalanceConfig {
                max_hidden_frames: 0,
                ..WhiteBalanceConfig::default()
            },
            ..ViewfinderConfig::default()
        },
        video_path_ab: VideoPathAbConfig {
            encoder_write: write,
            ..VideoPathAbConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

/// Свой сюжет у каждого кадра, резко непохожий на соседние: перепутанный порядок или повтор кадра виден по байтам.
fn scenes(count: usize) -> Vec<CellValues> {
    let distinct = [(700, 200, 150), (150, 700, 200), (200, 150, 700), (600, 600, 120)];
    (0..count)
        .map(|index| {
            let (red, green, blue) = distinct[index % distinct.len()];
            CellValues { red, green, blue }
        })
        .collect()
}

fn attach(backend: &mut VulkanDisplayBackend, spec: VideoArmSpec, surface: NativeSurface) {
    arm(backend, spec);
    assert_eq!(
        attach_encoder_surface(backend, surface, &spec, RecordBoundary::from_nanos(frame_timestamp(0))),
        VideoProbeCommandOutcome::Applied
    );
}

/// Кадры камеры `indices` через взведённый путь, по одному проходу потока рендера на кадр.
fn feed(bench: &mut ViewfinderBench, indices: std::ops::Range<usize>) {
    for index in indices {
        offer(
            &bench.stream,
            bench.epoch,
            frame_timestamp(index),
            i64::try_from(index).expect("номер") + 1,
            &bench.returned,
        );
        let _ = bench
            .backend
            .render_with_video_steps(timing(u64::try_from(index).expect("номер")));
        std::thread::sleep(WAKE_SPACING);
    }
}

/// Проходы без новых кадров: очередь доразбирается, отложенные показы уходят.
fn drain(bench: &mut ViewfinderBench, from_tick: u64) {
    for tick in from_tick..from_tick + 24 {
        let _ = bench.backend.render_with_video_steps(timing(tick));
        std::thread::sleep(WAKE_SPACING);
    }
}

fn video_probe(backend: &mut VulkanDisplayBackend) -> VideoProbeSinkDiagnostics {
    backend.diagnostics().viewfinder.expect("видоискатель").video_probe
}

fn picture_format(format: SumPixelFormat) -> vk::Format {
    match format {
        SumPixelFormat::Rgba8 => vk::Format::R8G8B8A8_UNORM,
        SumPixelFormat::Bgra8 => vk::Format::B8G8R8A8_UNORM,
        SumPixelFormat::A2B10G10R10 => vk::Format::A2B10G10R10_UNORM_PACK32,
        other => panic!("неожиданный формат картинки кодера: {other:?}"),
    }
}

/// Байты кадра равны независимому переводу картинки кодера того же кадра (допуск — один код).
fn assert_converted(taken: &Taken, picture: &ReadyPicture, colour: Colour) {
    let (pixels, matrix) = colour.layout();
    assert_eq!((taken.width, taken.height), (picture.width, picture.height));
    assert_eq!(taken.pixels, pixels);
    assert_eq!(Some(taken.bytes.len()), pixels.frame_bytes(taken.width, taken.height));
    let rgb = rgb_of_picture(&picture.bytes, picture_format(picture.format)).expect("формат картинки");
    let expected = reference_codes(&rgb, picture.width as usize, pixels, matrix);
    let actual = frame_codes(&taken.bytes, pixels).expect("младшие биты P010 нулевые");
    let difference = largest_code_difference(&actual, &expected).expect("столько же отсчётов");
    assert!(
        difference <= 1,
        "кадр {}: расхождение с эталоном {difference} кодов",
        taken.present_id
    );
}

/// Запись `FRAMES` кадров с приёмником и суммами.
struct Recording {
    taken: Vec<Taken>,
    calls: Vec<String>,
    presented: Vec<PresentedFrame>,
    pictures: Vec<(VideoFrameSum, ReadyPicture)>,
    probe: VideoProbeSinkDiagnostics,
    direct_frames: u64,
}

fn record(colour: Colour, write: EncoderWritePolicy, with_receiver: bool) -> Option<Recording> {
    let pictures = Arc::new(Pictures::default());
    let mut bench =
        ViewfinderBench::start_with_frame_sums(&config(write), &scenes(FRAMES), Arc::clone(&pictures) as _)?;
    let receiver =
        with_receiver.then(|| Receiver::new(colour.request(3, WhenBuffersAreTaken::SkipFrame), Keeping::Release));
    let (surface, presented) = encoder_surface(receiver.as_ref());
    attach(&mut bench.backend, colour.spec(), surface);
    feed(&mut bench, 0..FRAMES);
    drain(&mut bench, FRAMES as u64);
    let probe = video_probe(&mut bench.backend);
    let direct_frames = bench.backend.diagnostics().video_path_timing.encoder_routes.direct;
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(FRAMES - 1)),
    );
    bench.finish();
    let presented = presented.lock().expect("показы").clone();
    Some(Recording {
        taken: receiver.as_ref().map(|receiver| receiver.taken()).unwrap_or_default(),
        calls: receiver.as_ref().map(|receiver| receiver.calls()).unwrap_or_default(),
        presented,
        pictures: pictures.all(),
        probe,
        direct_frames,
    })
}

// ---------------------------------------------------------------------------------------------------------------------
// Тесты

#[test]
fn sdr_and_hlg_recordings_reach_the_receiver_in_order_as_the_converted_encoder_picture() {
    let all_stamps: Vec<i64> = (0..FRAMES).map(frame_timestamp).collect();
    for colour in [Colour::Sdr, Colour::Hlg] {
        for write in [EncoderWritePolicy::Direct, EncoderWritePolicy::Copy] {
            let Some(run) = record(colour, write, true) else {
                return;
            };
            let what = format!("{colour:?} {write:?}");
            assert!(!run.probe.failed, "{what}: {:?}", run.probe.last_error);
            assert_eq!(run.probe.drops_encoder_busy, 0, "{what}");
            let ids: Vec<u32> = run.taken.iter().map(|frame| frame.present_id).collect();
            assert_eq!(
                ids,
                (1..=FRAMES as u32).collect::<Vec<_>>(),
                "{what}: по порядку без пропусков"
            );
            assert_eq!(
                run.taken.iter().map(|frame| frame.pts_ns).collect::<Vec<_>>(),
                all_stamps,
                "{what}: метки кадров"
            );
            // Приёмник получает кадр, и только потом окно узнаёт о показе — с теми же номером и меткой.
            let expected_calls: Vec<String> = ids
                .iter()
                .flat_map(|id| [format!("accept {id}"), format!("presented {id}")])
                .collect();
            assert_eq!(run.calls, expected_calls, "{what}");
            assert_eq!(run.presented.len(), FRAMES, "{what}");
            assert_eq!(run.pictures.len(), FRAMES, "{what}: картинка на каждый кадр");
            for (taken, (sum, picture)) in run.taken.iter().zip(&run.pictures) {
                assert_eq!(sum.pts_ns, taken.pts_ns, "{what}");
                assert_converted(taken, picture, colour);
                let ten_bit = picture.format == SumPixelFormat::A2B10G10R10;
                assert_eq!(ten_bit, colour == Colour::Hlg, "{what}: формат своей картинки");
            }
            assert!(
                run.taken.windows(2).all(|pair| pair[0].bytes != pair[1].bytes),
                "{what}: у каждого кадра свой сюжет"
            );
            // Прямая запись ISP в свои картинки работает так же, как в картинки swapchain.
            let expected_direct = if write == EncoderWritePolicy::Direct {
                FRAMES as u64
            } else {
                0
            };
            assert_eq!(run.direct_frames, expected_direct, "{what}");
        }
    }
}

#[test]
fn without_a_receiver_the_swapchain_path_stays_and_gives_the_same_eight_bit_picture() {
    let rgb = |picture: &ReadyPicture| rgb_of_picture(&picture.bytes, picture_format(picture.format)).expect("формат");
    for write in [EncoderWritePolicy::Copy, EncoderWritePolicy::Direct] {
        let (Some(plain), Some(own)) = (record(Colour::Sdr, write, false), record(Colour::Sdr, write, true)) else {
            return;
        };
        assert!(plain.taken.is_empty());
        assert_eq!(
            plain.presented.len(),
            FRAMES,
            "{write:?}: окно узнаёт о каждом показе, как раньше"
        );
        assert_eq!(
            plain.pictures.len(),
            FRAMES,
            "{write:?}: картинка отдаётся и со swapchain"
        );
        assert_eq!(own.pictures.len(), FRAMES);
        for ((plain_sum, plain_picture), (own_sum, own_picture)) in plain.pictures.iter().zip(&own.pictures) {
            assert_eq!(plain_sum.pts_ns, own_sum.pts_ns);
            // Порядок каналов у swapchain и своей картинки может отличаться: сравниваются цвета.
            assert_eq!(
                rgb(plain_picture),
                rgb(own_picture),
                "{write:?}: кадр {}",
                plain_sum.pts_ns
            );
        }
    }
}

#[test]
fn a_receiver_holding_every_buffer_loses_frames_visibly_and_recording_resumes_when_it_lets_go() {
    const HELD_FRAMES: usize = 30;
    const AFTER: usize = 8;
    let journal = probe::JournalProbe::recording("ready-busy");
    let Some(mut bench) = ViewfinderBench::start_with_prebuilt_import_and_journal(
        &config(EncoderWritePolicy::Direct),
        neutral_gray(),
        HELD_FRAMES + AFTER,
        journal.sink(),
    ) else {
        return;
    };
    let receiver = Receiver::new(Colour::Sdr.request(2, WhenBuffersAreTaken::SkipFrame), Keeping::Hold);
    let (surface, _presented) = encoder_surface(Some(&receiver));
    attach(&mut bench.backend, Colour::Sdr.spec(), surface);
    feed(&mut bench, 0..HELD_FRAMES);
    assert_eq!(receiver.taken().len(), 2, "кадров ровно столько, сколько буферов");
    let lost_while_held = video_probe(&mut bench.backend).drops_encoder_busy;
    assert!(lost_while_held > 0, "занятые буферы дают потерю в счётчиках");

    receiver.release_all();
    feed(&mut bench, HELD_FRAMES..HELD_FRAMES + AFTER);
    drain(&mut bench, (HELD_FRAMES + AFTER) as u64);
    let probe = video_probe(&mut bench.backend);
    assert!(!probe.failed, "{:?}", probe.last_error);
    let taken = receiver.taken();
    assert_eq!(
        taken.iter().map(|frame| frame.present_id).collect::<Vec<_>>(),
        (1..=taken.len() as u32).collect::<Vec<_>>(),
        "после освобождения кадры идут дальше без дыр в номерах"
    );
    assert_eq!(
        taken.last().map(|frame| frame.pts_ns),
        Some(frame_timestamp(HELD_FRAMES + AFTER - 1)),
        "последний кадр камеры дошёл до приёмника"
    );
    assert_eq!(
        taken.len() as u64 + probe.drops_encoder_busy,
        (HELD_FRAMES + AFTER) as u64,
        "каждый кадр либо отдан, либо посчитан потерянным"
    );
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(HELD_FRAMES + AFTER - 1)),
    );
    bench.finish();
    let file = journal.finish();
    let lost = file.events("frame_lost");
    assert_eq!(
        lost.len() as u64,
        probe.drops_encoder_busy,
        "журнал называет каждую потерю"
    );
    assert!(
        lost.iter().all(|record| record["reason"] == "encoder_busy"),
        "причина — кодер занят: {lost:?}"
    );
}

#[test]
fn a_patient_receiver_that_is_slow_loses_nothing() {
    const SLOW_FRAMES: usize = 24;
    let delay = Duration::from_millis(25);
    let Some(mut bench) = ViewfinderBench::start_with_scenes(&config(EncoderWritePolicy::Direct), &scenes(SLOW_FRAMES))
    else {
        return;
    };
    let receiver = Receiver::new(
        Colour::Sdr.request(2, WhenBuffersAreTaken::WaitAtMost(Duration::from_secs(20))),
        Keeping::ReleaseAfter(delay),
    );
    let (surface, _presented) = encoder_surface(Some(&receiver));
    attach(&mut bench.backend, Colour::Sdr.spec(), surface);
    feed(&mut bench, 0..SLOW_FRAMES);
    drain(&mut bench, SLOW_FRAMES as u64);
    let probe = video_probe(&mut bench.backend);
    assert!(!probe.failed, "{:?}", probe.last_error);
    assert_eq!((probe.drops_encoder_busy, probe.drops_queue_overflow), (0, 0));
    assert_eq!(
        receiver.taken().iter().map(|frame| frame.pts_ns).collect::<Vec<_>>(),
        (0..SLOW_FRAMES).map(frame_timestamp).collect::<Vec<_>>(),
        "все кадры камеры, хотя приёмник держит каждый по 25 мс"
    );
    stop_and_disarm(
        &mut bench.backend,
        RecordBoundary::from_nanos(frame_timestamp(SLOW_FRAMES - 1)),
    );
    bench.finish();
}

#[test]
fn a_patient_receiver_that_never_returns_fails_the_encoder_with_a_reason() {
    let Some(mut bench) = ViewfinderBench::start(&config(EncoderWritePolicy::Direct), neutral_gray(), FRAMES) else {
        return;
    };
    let receiver = Receiver::new(
        Colour::Sdr.request(2, WhenBuffersAreTaken::WaitAtMost(Duration::from_millis(100))),
        Keeping::Hold,
    );
    let (surface, _presented) = encoder_surface(Some(&receiver));
    attach(&mut bench.backend, Colour::Sdr.spec(), surface);
    feed(&mut bench, 0..FRAMES);
    drain(&mut bench, FRAMES as u64);
    let probe = video_probe(&mut bench.backend);
    assert!(probe.failed, "ошибка приёмника — это сбой записи, а не тихие пропуски");
    let error = probe.last_error.expect("причина названа");
    assert!(error.contains("не вернул"), "{error}");
    assert!(probe.drops_encoder_error > 0);
    // Второй кадр мог быть записан, но ещё не отдан: после сбоя отдавать его уже некому.
    assert!((1..=2).contains(&receiver.taken().len()), "{}", receiver.taken().len());
    stop_and_disarm(&mut bench.backend, video_path_rig::START_AT_ANY_FRAME);
    bench.finish();
}

#[test]
fn frames_held_by_the_receiver_survive_the_detach_of_the_encoder() {
    let Some(mut bench) = ViewfinderBench::start_with_scenes(&config(EncoderWritePolicy::Direct), &scenes(4)) else {
        return;
    };
    let receiver = Receiver::new(Colour::Hlg.request(8, WhenBuffersAreTaken::SkipFrame), Keeping::Hold);
    let (surface, _presented) = encoder_surface(Some(&receiver));
    attach(&mut bench.backend, Colour::Hlg.spec(), surface);
    feed(&mut bench, 0..4);
    drain(&mut bench, 4);
    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(3)));
    // Отключение прошло целиком, пока приёмник держит все свои кадры.
    bench.finish();
    let accepted: Vec<Vec<u8>> = receiver.taken().into_iter().map(|frame| frame.bytes).collect();
    assert_eq!(accepted.len(), 4);
    assert_eq!(
        receiver.held_bytes(),
        accepted,
        "удержанные кадры читаются и не изменились"
    );
    receiver.release_all();
}

#[test]
fn pause_leaves_no_gap_in_frame_numbers_and_moves_the_stamps_back() {
    let Some(mut bench) = ViewfinderBench::start_with_scenes(&config(EncoderWritePolicy::Direct), &scenes(FRAMES))
    else {
        return;
    };
    let receiver = Receiver::new(Colour::Sdr.request(3, WhenBuffersAreTaken::SkipFrame), Keeping::Release);
    let (surface, _presented) = encoder_surface(Some(&receiver));
    attach(&mut bench.backend, Colour::Sdr.spec(), surface);
    feed(&mut bench, 0..4);
    drain(&mut bench, 4);
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Pause {
            at: RecordBoundary::from_nanos(frame_timestamp(4)),
        }),
        VideoProbeCommandOutcome::Applied
    );
    feed(&mut bench, 4..8);
    drain(&mut bench, 8);
    assert_eq!(receiver.taken().len(), 4, "в паузе кадры не пишутся");
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Resume {
            at: RecordBoundary::from_nanos(frame_timestamp(8)),
            paused_offset: PausedOffset::from_nanos(frame_timestamp(8) - frame_timestamp(4)),
        }),
        VideoProbeCommandOutcome::Applied
    );
    feed(&mut bench, 8..FRAMES);
    drain(&mut bench, FRAMES as u64);
    let taken = receiver.taken();
    assert_eq!(
        taken.iter().map(|frame| frame.present_id).collect::<Vec<_>>(),
        (1..=8).collect::<Vec<u32>>()
    );
    assert_eq!(
        taken.iter().map(|frame| frame.pts_ns).collect::<Vec<_>>(),
        (0..8).map(frame_timestamp).collect::<Vec<_>>(),
        "метки на шкале файла: пауза вычтена"
    );
    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(FRAMES)));
    bench.finish();
}

#[test]
fn the_picture_in_picture_card_is_part_of_the_delivered_frame_on_both_write_routes() {
    for write in [EncoderWritePolicy::Direct, EncoderWritePolicy::Copy] {
        let pictures = Arc::new(Pictures::default());
        let Some(mut rig) = DualRig::with_frame_sums(config(write), Arc::clone(&pictures) as _) else {
            return;
        };
        let receiver = Receiver::new(
            Colour::Sdr.request(4, WhenBuffersAreTaken::WaitAtMost(Duration::from_secs(20))),
            Keeping::Release,
        );
        let (surface, _presented) = encoder_surface(Some(&receiver));
        let spec = spec_30(rear_plus_front());
        arm(&mut rig.backend, spec);
        assert_eq!(
            attach_encoder_surface(&mut rig.backend, surface, &spec, video_path_rig::START_AT_ANY_FRAME),
            VideoProbeCommandOutcome::Applied
        );
        for _ in 0..8 {
            rig.tick_both_cameras();
        }
        let probe = video_probe(&mut rig.backend);
        assert!(!probe.failed, "{write:?}: {:?}", probe.last_error);
        stop_and_disarm(&mut rig.backend, RecordBoundary::from_nanos(rig.now_ns));
        let routes = rig.backend.diagnostics().video_path_timing.encoder_routes;
        assert_eq!(
            routes.direct > 0,
            write == EncoderWritePolicy::Direct,
            "{write:?}: {routes:?}"
        );
        rig.finish();
        let taken = receiver.taken();
        let pictures = pictures.all();
        assert!(!taken.is_empty(), "{write:?}");
        assert_eq!(taken.len(), pictures.len(), "{write:?}");
        for (frame, (_, picture)) in taken.iter().zip(&pictures) {
            assert_converted(frame, picture, Colour::Sdr);
        }
        // Карточка фронтальной камеры (другого цвета) действительно лежит в кадре поверх задней.
        let (_, last) = pictures.last().expect("есть кадры");
        let mut colours: Vec<&[u8]> = last.bytes.chunks_exact(4).collect();
        colours.sort_unstable();
        let background = colours[colours.len() / 2];
        let foreign = colours
            .iter()
            .filter(|colour| {
                colour
                    .iter()
                    .zip(background)
                    .any(|(&value, &base)| value.abs_diff(base) > 40)
            })
            .count();
        let share = foreign as f64 / colours.len() as f64;
        assert!(
            (0.02..0.3).contains(&share),
            "{write:?}: доля пикселей карточки {share}"
        );
    }
}
