//! Сквозные GPU-тесты «фото во время записи видео» (`VD19`) на настоящем `VulkanDisplayBackend` (RADV, headless).
//!
//! Корень отказа на телефоне 09.12 («таймаут GPU HEIF видеофото: timed out waiting on channel», фото не
//! сохранено): задание видеофото двигалось только опросом из `collect_slot`, то есть когда у шага или тика
//! освобождался слот кольца. Пробуждение без нового кадра камеры и без тика показа задание не двигало, приложение
//! ждало ответ весь срок. Здесь закреплено:
//!
//! * фото из записи (после паузы и возобновления) отвечает кадром на пробуждениях ТОЛЬКО шагов видео — без новых
//!   кадров камеры и без тиков показа — на обеих цепочках и в обоих форматах;
//! * то же при кадрах и тиках показа (обычный ход потока);
//! * запрос без живого кадра получает типизированный отказ сразу, а не молчание;
//! * снятие взвода с фото в полёте отвечает приложению и не уничтожает выход цепочки, пока GPU его читает.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};
use std::time::{Duration, Instant};

use render_loop::backend::DisplayBackend;
use render_loop::config::{DisplayColorConfig, RenderLoopConfig, ViewfinderConfig, WhiteBalanceConfig};
use render_loop::viewfinder::{
    ABANDONED_WITHOUT_ANSWER, PausedOffset, RecordBoundary, StillResponder, VIDEO_STILL_REPLY_DEADLINE, VideoArmSpec,
    VideoProbeChainMode, VideoProbeColorMode, VideoProbeCommand, VideoProbeCommandOutcome, VideoProbeTargetExtent,
    VideoStillAnswer, VideoStillFormat, VideoStillKind, VideoStillPixels, VideoStillRequest,
};
use shell_contract::clock::BoottimeNanos;
use shell_contract::clock::MonotonicNanos;
use shell_contract::time_source::TimeSource;
use shell_contract::time_source::fake::ManualTimeSource;
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::{START_AT_ANY_FRAME, arm, arm_spec, attach_encoder_command, stop_and_disarm};
use viewfinder_rig::{ViewfinderBench, frame_timestamp, neutral_gray};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
/// Сколько тест ждёт ответ рендера. Меньше срока задания (3 с): отказ по сроку тест не должен выдавать за успех.
const ANSWER_WAIT: Duration = Duration::from_millis(2_500);
/// Кадров сюжета в стенде: с запасом на кадры до и после паузы.
const BENCH_FRAMES: usize = 200;

fn bench_config() -> RenderLoopConfig {
    let white = WhiteBalanceConfig {
        max_hidden_frames: 0,
        ..WhiteBalanceConfig::default()
    };
    RenderLoopConfig {
        display_color: DisplayColorConfig::SrgbOnly,
        preferred_frame_rate_hz: 60.0,
        viewfinder: ViewfinderConfig {
            white_balance: white,
            ..ViewfinderConfig::default()
        },
        ..RenderLoopConfig::default()
    }
}

fn spec(chain_mode: VideoProbeChainMode) -> VideoArmSpec {
    arm_spec(ENCODER_EXTENT, VideoProbeColorMode::Sdr8, VideoFps::Fps30, chain_mode)
}

/// Как поток рендера будит бэкенд, пока видеофото ждёт ответа.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wakes {
    /// Только шаги видео, кадров камеры нет, тиков показа нет (худший случай для опроса «по слоту»).
    StepsOnlyWithoutNewFrames,
    /// Обычный ход: кадр камеры доходит до изображения и показывается.
    PresentWithNewFrames,
}

/// Бэкенд в записи после паузы и возобновления: взвод, кодер, 2 кадра, пауза на 3 кадра, возобновление, 2 кадра.
fn recording_after_pause_and_resume(chain_mode: VideoProbeChainMode) -> Option<(ViewfinderBench, Arc<Journal>)> {
    let mut bench = ViewfinderBench::start(&bench_config(), neutral_gray(), BENCH_FRAMES)?;
    let journal = record_with_pause_and_resume(&mut bench, chain_mode);
    Some((bench, journal))
}

/// Тот же ход на готовом стенде (например, с подменёнными часами порта).
fn record_with_pause_and_resume(bench: &mut ViewfinderBench, chain_mode: VideoProbeChainMode) -> Arc<Journal> {
    let journal = Arc::new(Journal::default());
    let spec = spec(chain_mode);
    arm(&mut bench.backend, spec);
    assert_eq!(
        attach_encoder_command(&mut bench.backend, &journal, 20, &spec, START_AT_ANY_FRAME),
        VideoProbeCommandOutcome::Applied
    );
    bench.show_next_frame();
    bench.show_next_frame();
    let pause_at = RecordBoundary::from_nanos(frame_timestamp(2));
    let resume_at = RecordBoundary::from_nanos(frame_timestamp(5));
    let paused_offset = PausedOffset::from_nanos(frame_timestamp(5) - frame_timestamp(2));
    assert_eq!(
        bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::Pause { at: pause_at }),
        VideoProbeCommandOutcome::Applied
    );
    for _ in 0..3 {
        bench.show_next_frame();
    }
    assert_eq!(
        bench.backend.apply_video_probe_command(VideoProbeCommand::Resume {
            at: resume_at,
            paused_offset,
        }),
        VideoProbeCommandOutcome::Applied
    );
    bench.show_next_frame();
    bench.show_next_frame();
    journal
}

/// Отправляет запрос видеофото и возвращает получателя ответа.
fn request_still(
    bench: &mut ViewfinderBench,
    format: VideoStillFormat,
) -> (VideoProbeCommandOutcome, Receiver<VideoStillAnswer>) {
    request_still_created_ago(bench, format, Duration::ZERO)
}

/// То же для запроса, который приложение создало `waited_already` назад (команда пролежала в очереди рендера).
fn request_still_created_ago(
    bench: &mut ViewfinderBench,
    format: VideoStillFormat,
    waited_already: Duration,
) -> (VideoProbeCommandOutcome, Receiver<VideoStillAnswer>) {
    let (sender, receiver) = sync_channel(1);
    let request =
        VideoStillRequest::new(format, StillResponder::new(sender), std::time::Instant::now()).aged_by(waited_already);
    let outcome = bench
        .backend
        .apply_video_probe_command(VideoProbeCommand::CaptureVideoStill(request));
    (outcome, receiver)
}

/// Будит бэкенд по сценарию `wakes`, пока не придёт ответ или не выйдет `ANSWER_WAIT`.
fn wait_for_answer(
    bench: &mut ViewfinderBench,
    receiver: &Receiver<VideoStillAnswer>,
    wakes: Wakes,
) -> Option<VideoStillAnswer> {
    let started = Instant::now();
    let mut tick = 10_000_u64;
    while started.elapsed() < ANSWER_WAIT {
        match wakes {
            Wakes::PresentWithNewFrames => bench.show_next_frame(),
            Wakes::StepsOnlyWithoutNewFrames => {
                tick += 1;
                bench.backend.run_video_steps(MonotonicNanos::from_nanos(
                    i64::try_from(tick).expect("тик") * 1_000_000,
                ));
                std::thread::sleep(Duration::from_millis(3));
            }
        }
        if let Ok(answer) = receiver.try_recv() {
            return Some(answer);
        }
    }
    None
}

fn still_during_recording_case(chain_mode: VideoProbeChainMode, heif: bool, wakes: Wakes) {
    let Some((mut bench, journal)) = recording_after_pause_and_resume(chain_mode) else {
        return;
    };
    let format = if heif {
        VideoStillFormat::Heif {
            surface: fake_surface(&journal, 21),
        }
    } else {
        VideoStillFormat::Jpeg
    };
    let (outcome, receiver) = request_still(&mut bench, format);
    assert_eq!(
        outcome,
        VideoProbeCommandOutcome::Applied,
        "запрос принят живой цепочкой"
    );

    let answer = wait_for_answer(&mut bench, &receiver, wakes).unwrap_or_else(|| {
        panic!(
            "{chain_mode:?} heif={heif} {wakes:?}: ответа на видеофото нет за {ANSWER_WAIT:?} (тихая потеря запроса)"
        )
    });
    let captured = answer.unwrap_or_else(|reason| panic!("{chain_mode:?} heif={heif} {wakes:?}: отказ: {reason}"));
    assert_eq!(
        captured.kind,
        if heif {
            VideoStillKind::Heif
        } else {
            VideoStillKind::Jpeg
        }
    );
    assert!(
        captured.width > 0 && captured.height > 0,
        "размер кадра фото: {captured:?}"
    );
    if heif {
        assert_eq!(
            captured.pixels,
            VideoStillPixels::InEncoderSurface,
            "HEIF идёт GPU-в-GPU без копии на CPU"
        );
    } else {
        let expected_len = usize::try_from(captured.width * captured.height * 4).expect("размер");
        let rgba_bytes = captured.rgba_bytes().expect("у JPEG есть пиксели на стороне хоста");
        assert_eq!(rgba_bytes.len(), expected_len);
        assert!(
            rgba_bytes.iter().any(|&byte| byte > 0),
            "фото из записи не чёрное: в кадре серый сюжет"
        );
    }

    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(6)));
    bench.finish();
}

#[test]
fn unified_chain_jpeg_still_after_pause_is_answered_by_step_wakes_alone() {
    still_during_recording_case(
        VideoProbeChainMode::UnifiedVideoIsp,
        false,
        Wakes::StepsOnlyWithoutNewFrames,
    );
}

#[test]
fn unified_chain_heif_still_after_pause_is_answered_by_step_wakes_alone() {
    still_during_recording_case(
        VideoProbeChainMode::UnifiedVideoIsp,
        true,
        Wakes::StepsOnlyWithoutNewFrames,
    );
}

#[test]
fn legacy_chain_jpeg_still_after_pause_is_answered_by_step_wakes_alone() {
    still_during_recording_case(
        VideoProbeChainMode::LegacyViewfinderUpscale,
        false,
        Wakes::StepsOnlyWithoutNewFrames,
    );
}

#[test]
fn legacy_chain_heif_still_after_pause_is_answered_by_step_wakes_alone() {
    still_during_recording_case(
        VideoProbeChainMode::LegacyViewfinderUpscale,
        true,
        Wakes::StepsOnlyWithoutNewFrames,
    );
}

#[test]
fn unified_chain_stills_after_pause_are_answered_while_frames_and_display_ticks_flow() {
    still_during_recording_case(VideoProbeChainMode::UnifiedVideoIsp, false, Wakes::PresentWithNewFrames);
    still_during_recording_case(VideoProbeChainMode::UnifiedVideoIsp, true, Wakes::PresentWithNewFrames);
}

/// Запрос до первого живого кадра: типизированный отказ в канал сразу, исход команды — `Rejected` с той же причиной.
#[test]
fn still_request_before_any_live_frame_is_refused_with_a_reason_not_silence() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), 4) else {
        return;
    };
    arm(&mut bench.backend, spec(VideoProbeChainMode::UnifiedVideoIsp));
    let (outcome, receiver) = request_still(&mut bench, VideoStillFormat::Jpeg);
    let VideoProbeCommandOutcome::Rejected { reason } = outcome else {
        panic!("без живого кадра ожидался отказ, получено {outcome:?}");
    };
    let answer = receiver.try_recv().expect("отказ обязан лежать в канале сразу");
    assert_eq!(
        answer,
        Err(reason.clone()),
        "приложению уходит та же причина, что и в исходе команды"
    );
    assert_ne!(
        reason, ABANDONED_WITHOUT_ANSWER,
        "это осознанный отказ, а не брошенный запрос"
    );
    bench.finish();
}

/// Снятие взвода с фото в полёте: приложение получает ответ (кадр или типизированный отказ), а выход цепочки не
/// уничтожается, пока команды видеофото ещё держат его (validation: `vkDestroyImageView ... in use`).
#[test]
fn disarm_with_a_still_in_flight_answers_the_app_and_destroys_nothing_in_use() {
    let Some((mut bench, _journal)) = recording_after_pause_and_resume(VideoProbeChainMode::UnifiedVideoIsp) else {
        return;
    };
    let (outcome, receiver) = request_still(&mut bench, VideoStillFormat::Jpeg);
    assert_eq!(outcome, VideoProbeCommandOutcome::Applied);

    // Сразу стоп и снятие, без единого пробуждения между запросом и снятием.
    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(6)));

    let answer = receiver
        .try_recv()
        .expect("к концу снятия взвода приложение уже получило ответ на видеофото");
    if let Err(reason) = &answer {
        assert_ne!(
            reason, ABANDONED_WITHOUT_ANSWER,
            "отказ осознанный и называет причину: {reason}"
        );
    }
    // `finish` проверяет отсутствие ошибок validation и утечек лизингов.
    bench.finish();
}

/// Корень телефона 09.12 («рендер не ответил на HEIF видеофото за 5000 мс»): команда пролежала в очереди занятого
/// потока рендера, и срок рендера шёл с её взятия, а не с создания запроса. Теперь команда, пролежавшая весь срок,
/// отклоняется при взятии с причиной «ждала в очереди» — приложение получает ответ, а не собственный таймаут.
#[test]
fn a_still_that_waited_its_whole_deadline_in_the_queue_is_refused_on_pickup_naming_the_queue() {
    let Some((mut bench, _journal)) = recording_after_pause_and_resume(VideoProbeChainMode::UnifiedVideoIsp) else {
        return;
    };
    let waited = VIDEO_STILL_REPLY_DEADLINE + Duration::from_millis(500);
    let (outcome, receiver) = request_still_created_ago(&mut bench, VideoStillFormat::Jpeg, waited);
    let VideoProbeCommandOutcome::Rejected { reason } = outcome else {
        panic!("запрос, прождавший срок в очереди, обязан быть отклонён при взятии: {outcome:?}");
    };
    assert!(reason.contains("очереди"), "причина называет очередь: {reason}");
    assert_eq!(
        receiver.try_recv(),
        Ok(Err(reason)),
        "тот же отказ лежит в канале приложения"
    );
    bench.finish();
}

/// Запрос принят живой цепочкой, но к срокам запроса задание не завершено: рендер, пробуждаясь только шагами видео
/// (ни кадров, ни тиков показа), сам отказывает по сроку ОТ СОЗДАНИЯ ЗАПРОСА и называет этап, а не молчит.
#[test]
fn a_still_not_finished_within_its_deadline_gets_a_refusal_naming_the_stage_on_step_wakes_alone() {
    let Some((mut bench, _journal)) = recording_after_pause_and_resume(VideoProbeChainMode::UnifiedVideoIsp) else {
        return;
    };
    let margin = Duration::from_millis(400);
    // Запрос создан за `срок - запас` до взятия: при взятии он ещё в сроке и принимается.
    let waited = VIDEO_STILL_REPLY_DEADLINE - margin;
    let (outcome, receiver) = request_still_created_ago(&mut bench, VideoStillFormat::Jpeg, waited);
    assert_eq!(
        outcome,
        VideoProbeCommandOutcome::Applied,
        "в сроке задание принимается"
    );
    assert!(receiver.try_recv().is_err(), "до первого пробуждения ответа нет");

    // Поток рендера «не успел» пробудиться до конца срока (занят): первое же пробуждение после срока обязано отказать.
    std::thread::sleep(margin + Duration::from_millis(100));
    let answer = wait_for_answer(&mut bench, &receiver, Wakes::StepsOnlyWithoutNewFrames)
        .expect("пробуждение после срока обязано дать ответ, а не молчание");
    let reason = answer.expect_err("за сроком ответ — типизированный отказ, а не кадр");
    assert!(
        reason.contains("этап") && reason.contains("мс от запроса"),
        "отказ называет этап и срок от запроса: {reason}"
    );
    assert_ne!(reason, ABANDONED_WITHOUT_ANSWER);
    bench.finish();
}

fn heif_format(journal: &Arc<Journal>, generation: u64) -> VideoStillFormat {
    VideoStillFormat::Heif {
        surface: fake_surface(journal, generation),
    }
}

/// Сумма потерь кадров видео по всем причинам: фото не должно её менять ни на единицу.
fn video_drops_total(bench: &mut ViewfinderBench) -> u64 {
    let probe = bench
        .backend
        .diagnostics()
        .viewfinder
        .expect("видоискатель")
        .video_probe;
    probe.drops_camera_lost
        + probe.drops_queue_overflow
        + probe.drops_encoder_busy
        + probe.drops_encoder_error
        + probe.drops_render_not_live
}

/// Обратное давление: пока первое фото в работе, второе получает явный отказ «ещё выполняется» (и исходом команды, и в
/// своём канале), а первое всё равно отвечает кадром. Когда первое закончилось, слот свободен — третье принимается.
/// Для HEIF «в работе» включает хвост на рабочем потоке: слот держится, пока он не ответил приложению.
#[test]
fn a_second_still_during_the_first_is_refused_and_the_slot_returns_when_the_first_is_done() {
    for first_is_heif in [false, true] {
        let Some((mut bench, journal)) = recording_after_pause_and_resume(VideoProbeChainMode::UnifiedVideoIsp) else {
            return;
        };
        let first_format = if first_is_heif {
            heif_format(&journal, 21)
        } else {
            VideoStillFormat::Jpeg
        };
        let (first_outcome, first_receiver) = request_still(&mut bench, first_format);
        assert_eq!(first_outcome, VideoProbeCommandOutcome::Applied, "heif={first_is_heif}");

        let (second_outcome, second_receiver) = request_still(&mut bench, VideoStillFormat::Jpeg);
        let VideoProbeCommandOutcome::Rejected { reason } = second_outcome else {
            panic!("heif={first_is_heif}: второе фото при первом в работе обязано быть отклонено: {second_outcome:?}");
        };
        assert!(reason.contains("ещё выполняется"), "{reason}");
        assert_eq!(
            second_receiver.try_recv(),
            Ok(Err(reason)),
            "та же причина лежит в канале второго запроса"
        );

        let first_answer =
            wait_for_answer(&mut bench, &first_receiver, Wakes::PresentWithNewFrames).expect("первое фото отвечает");
        first_answer.expect("первое фото снято, несмотря на отказ второму");

        let (third_outcome, third_receiver) = request_still(&mut bench, VideoStillFormat::Jpeg);
        assert_eq!(
            third_outcome,
            VideoProbeCommandOutcome::Applied,
            "heif={first_is_heif}: после ответа на первое слот свободен"
        );
        wait_for_answer(&mut bench, &third_receiver, Wakes::PresentWithNewFrames)
            .expect("третье фото отвечает")
            .expect("третье фото снято");
        stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(6)));
        bench.finish();
    }
}

/// Критерий приёмки 5 («фото во время записи не даёт ни одного потерянного кадра видео») на стенде шагов: HEIF-фото
/// посреди записи (подключение кодера фото идёт на рабочем потоке), кадры камеры продолжают идти — число потерянных
/// кадров видео за время фото не меняется, а фото получено в размере файла с кадром в поверхности кодера.
#[test]
fn a_heif_still_in_the_middle_of_a_recording_loses_no_video_frame() {
    let Some((mut bench, journal)) = recording_after_pause_and_resume(VideoProbeChainMode::UnifiedVideoIsp) else {
        return;
    };
    let drops_before = video_drops_total(&mut bench);
    let (outcome, receiver) = request_still(&mut bench, heif_format(&journal, 21));
    assert_eq!(outcome, VideoProbeCommandOutcome::Applied);
    let captured = wait_for_answer(&mut bench, &receiver, Wakes::PresentWithNewFrames)
        .expect("фото отвечает")
        .expect("фото снято");
    assert_eq!(captured.kind, VideoStillKind::Heif);
    assert_eq!(
        (captured.width, captured.height),
        (ENCODER_EXTENT.width, ENCODER_EXTENT.height),
        "фото в размере файла"
    );
    // Ещё несколько кадров после фото: запись идёт дальше как ни в чём не бывало.
    for _ in 0..3 {
        bench.show_next_frame();
    }
    assert_eq!(
        video_drops_total(&mut bench),
        drops_before,
        "за время фото не потеряно ни одного кадра видео"
    );
    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(6)));
    bench.finish();
}

/// Снятие взвода, когда HEIF-фото уже на хвосте (композиция закончена, подключение кодера и показ идут на рабочем
/// потоке): приложение получает ответ (кадр либо типизированный отказ), поток хвоста не остаётся без владельца, а
/// validation не видит уничтожения объектов, которые GPU ещё читает.
#[test]
fn disarm_with_a_heif_still_on_the_worker_tail_answers_the_app_and_destroys_nothing_in_use() {
    let Some((mut bench, journal)) = recording_after_pause_and_resume(VideoProbeChainMode::UnifiedVideoIsp) else {
        return;
    };
    let (outcome, receiver) = request_still(&mut bench, heif_format(&journal, 21));
    assert_eq!(outcome, VideoProbeCommandOutcome::Applied);
    // Даём композиции закончиться и хвосту стартовать (пробуждения только шагами видео).
    let mut tick = 20_000_u64;
    for _ in 0..4 {
        tick += 1;
        bench.backend.run_video_steps(MonotonicNanos::from_nanos(
            i64::try_from(tick).expect("тик") * 1_000_000,
        ));
        std::thread::sleep(Duration::from_millis(15));
    }
    stop_and_disarm(&mut bench.backend, RecordBoundary::from_nanos(frame_timestamp(6)));
    let answer = receiver
        .recv_timeout(ANSWER_WAIT)
        .expect("к концу снятия взвода приложение получило ответ на HEIF-фото");
    if let Err(reason) = &answer {
        assert_ne!(
            reason, ABANDONED_WITHOUT_ANSWER,
            "отказ осознанный и называет причину: {reason}"
        );
    }
    bench.finish();
}

/// Срок ответа видеофото считается по часам порта: запрос, пролежавший в очереди дольше срока ПО ПОРТУ, получает
/// отказ, а свежий на стоящих часах принимается и отвечает кадром.
#[test]
fn the_reply_deadline_of_a_video_still_runs_on_port_time() {
    let Some(mut bench) = ViewfinderBench::start(&bench_config(), neutral_gray(), BENCH_FRAMES) else {
        return;
    };
    let time = ManualTimeSource::starting_at(MonotonicNanos::from_nanos(0), BoottimeNanos::from_nanos(0));
    bench.reattach_with_time(time.clone());
    let _journal = record_with_pause_and_resume(&mut bench, VideoProbeChainMode::UnifiedVideoIsp);
    let send = |bench: &mut ViewfinderBench, requested_at| {
        let (sender, receiver) = sync_channel(1);
        let request = VideoStillRequest::new(VideoStillFormat::Jpeg, StillResponder::new(sender), requested_at);
        let outcome = bench
            .backend
            .apply_video_probe_command(VideoProbeCommand::CaptureVideoStill(request));
        (outcome, receiver)
    };

    let requested_at = time.instant();
    time.advance(VIDEO_STILL_REPLY_DEADLINE);
    let (outcome, receiver) = send(&mut bench, requested_at);
    assert!(
        matches!(outcome, VideoProbeCommandOutcome::Rejected { .. }),
        "{outcome:?}"
    );
    assert!(receiver.try_recv().expect("отказ отвечен сразу").is_err());

    let (outcome, receiver) = send(&mut bench, time.instant());
    assert_eq!(outcome, VideoProbeCommandOutcome::Applied);
    let answer = wait_for_answer(&mut bench, &receiver, Wakes::PresentWithNewFrames).expect("ответ есть");
    assert!(answer.is_ok(), "на стоящих часах срок не истёк: {answer:?}");
    bench.finish();
}
