//! Сквозной GPU-тест правки FixB2 #13 на настоящем `VulkanDisplayBackend` (RADV, headless): кадры, которые экран
//! прячет (холодный баланс белого), в файл не попадают как есть. Пока показывать нечего — их нет в файле и они
//! посчитаны; если экран уже показывал картинку — на их метку пишется размытый заполнитель.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod awb_support;
mod continuity_rig;
mod support;
mod video_path_rig;
mod vulkan_support;
mod white_engine;
mod white_rig;

use camera_contract::frame_passport::CaptureColorHints;
use continuity_rig::{MAIN, SIZE_A, SIZE_B, WIDE, dark, gray, passport as continuity_passport, test_continuity};
use render_loop::backend::DisplayBackend;
use render_loop::config::RevealExposureCheck;
use render_loop::config::WhiteBalanceConfig;
use render_loop::viewfinder::FrameLabel;
use render_loop::viewfinder::{
    VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, VideoProbeTargetExtent, WhiteLinks,
};
use std::sync::Arc;
use video_contract::VideoFps;
use video_path_rig::{RecordingSink, START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec};
use white_engine::{SCRIPTED_ID, Script, WhiteTestEngine, lamp_outcome, scripted_registry};
use white_rig::{FIRST_TS, FRAME_NANOS, rig_or_skip, scene_with_light_change};

const ENCODER_EXTENT: VideoProbeTargetExtent = VideoProbeTargetExtent { width: 128, height: 72 };
const FALLBACK_KELVIN: f64 = 5600.0;

fn spec_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::LegacyViewfinderUpscale,
    )
}

/// Диагностика видеопути стенда непрерывности.
fn unified_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

fn video_probe(rig: &mut continuity_rig::Rig) -> render_loop::viewfinder::VideoProbeSinkDiagnostics {
    rig.backend
        .diagnostics()
        .viewfinder
        .expect("диагностика видоискателя")
        .video_probe
}

/// Сколько тиков без кадров дать GPU дописать шаги и кодеру принять выходы.
const SETTLE_TICKS: usize = 6;

/// Радиус размытия заполнителя скрытого кадра (значение `HIDDEN_FRAME_BLUR_PX` видеопути, пиксели).
const HIDDEN_FRAME_BLUR_PX: f32 = 10.0;

/// Холодный баланс белого прячет первые кадры потока, а показанной картинки ещё не было: этих кадров нет в файле
/// (заполнить нечем), они посчитаны, а показанные кадры записаны все до одного.
#[test]
fn cold_start_hidden_frames_never_reach_the_file_and_are_counted() {
    let (registry, _log) = scripted_registry(
        Script::AnswerAfter {
            observed_frames: 4,
            outcome: lamp_outcome(2800.0),
        },
        scene_estimation::white_source::WhiteInputKind::ColorHints,
    );
    let links = WhiteLinks {
        sources: registry,
        ..WhiteLinks::default()
    };
    let mut engine = WhiteTestEngine::open(&links, FALLBACK_KELVIN, SCRIPTED_ID);
    let Some((mut rig, journal)) = rig_or_skip(
        scene_with_light_change(200, 1000),
        links,
        CaptureColorHints::default(),
        WhiteBalanceConfig::default(),
    ) else {
        return;
    };
    let (sink, log) = RecordingSink::new(&rig.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(&mut rig.backend, spec_60(), Box::new(sink), START_AT_ANY_FRAME);
    let _images = rig.drive(0..12, &|_| CaptureColorHints::default(), &mut |_| engine.react());
    for _ in 0..SETTLE_TICKS {
        rig.tick();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let hidden = rig.viewfinder().white_balance.hidden_frames_cold_start as usize;
    assert_eq!(hidden, 4, "источник ответил после 4 кадров: ровно столько скрыто");

    let probe = rig.viewfinder().video_probe;
    assert_eq!(probe.hidden_frames_unfilled, hidden as u64, "{probe:?}");
    assert_eq!(
        probe.hidden_frame_fillers, 0,
        "показанной картинки не было: заполнять нечем"
    );
    let written: Vec<i64> = log
        .lock()
        .expect("log")
        .presented
        .iter()
        .map(|(_, ts)| (ts - FIRST_TS) / FRAME_NANOS)
        .collect();
    assert_eq!(
        written,
        (hidden as i64..12).collect::<Vec<_>>(),
        "в файле ровно показанные кадры: скрытые отсутствуют, показанные не потеряны"
    );
    assert!(
        log.lock()
            .expect("log")
            .composed_windows
            .iter()
            .all(|(_, blur)| *blur == 0.0),
        "кадры без перехода пишутся без размытия"
    );
    rig.finish(&journal);
}

/// Шаг порядка кадров синтетического потока стенда непрерывности, нс.
const CONTINUITY_FRAME_STEP_NS: i64 = 16_666_667;

/// Экран прячет кадры нового потока (пока он не станет правдоподобным), а показанная картинка до этого была:
/// живой кадр в файл не идёт. КАЖДЫЙ скрытый кадр заменяется размытым заполнителем на своей метке: цепочка у видео
/// одна и проход ISP скрытого кадра перезаписывает выход, поэтому последний показанный кадр хранится отдельной копией
/// (`ShownFrameKeeper`), сделанной один раз при входе в скрытый отрезок. Дыр по меткам нет, «нечем заполнить» нет.
#[test]
fn frames_hidden_by_the_screen_never_reach_the_file_as_live_pictures() {
    let Some(rig) = continuity_rig::Rig::new(test_continuity(RevealExposureCheck::MeasuredAndPlausible), true) else {
        return;
    };
    let mut rig = rig.with_simulated_video_clock();
    let (sink, log) = RecordingSink::new(&rig.backend.context().clone(), ENCODER_EXTENT, Vec::new());
    arm_and_attach_sink(&mut rig.backend, unified_60(), Box::new(sink), START_AT_ANY_FRAME);
    let passport_a = Arc::new(continuity_passport(MAIN, SIZE_A));
    let passport_b = Arc::new(continuity_passport(WIDE, SIZE_B));
    let epoch_a = rig.begin(&passport_a);
    rig.feed_until_live(epoch_a, gray());
    rig.stream.producer().end_stream(epoch_a);
    for _ in 0..3 {
        rig.tick();
    }
    let before = video_probe(&mut rig);

    let first_hidden_ts = rig.next_sensor_ts;
    let epoch_b = rig.begin(&passport_b);
    let b_ticks = rig.feed_until_live(epoch_b, dark());
    let hidden = b_ticks.len() - 1;
    assert!(
        hidden >= 5,
        "до срока кадры B скрыты экраном подряд (не меньше пяти): {hidden}"
    );
    assert!(
        b_ticks[..hidden]
            .iter()
            .all(|tick| tick.record.label != FrameLabel::Live),
        "скрытые кадры на экране не живые"
    );
    for _ in 0..SETTLE_TICKS {
        rig.tick();
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let after = video_probe(&mut rig);
    let fillers = after.hidden_frame_fillers - before.hidden_frame_fillers;
    let unfilled = after.hidden_frames_unfilled - before.hidden_frames_unfilled;
    assert_eq!(
        fillers, hidden as u64,
        "каждый скрытый кадр заменён заполнителем из последнего показанного: {after:?}"
    );
    assert_eq!(unfilled, 0, "в файле нет дыр по меткам: {after:?}");

    // (индекс кадра относительно первого скрытого, радиус размытия) для всего, что легло в файл с этих меток.
    let written: Vec<(i64, f32)> = {
        let log = log.lock().expect("log");
        log.presented
            .iter()
            .zip(&log.composed_windows)
            .map(|((_, ts), (_, blur))| {
                (
                    (ts - first_hidden_ts + CONTINUITY_FRAME_STEP_NS / 2).div_euclid(CONTINUITY_FRAME_STEP_NS),
                    *blur,
                )
            })
            .filter(|(index, _)| *index >= 0)
            .collect()
    };
    for index in 0..hidden as i64 {
        let entries: Vec<f32> = written
            .iter()
            .filter(|(written_index, _)| *written_index == index)
            .map(|(_, blur)| *blur)
            .collect();
        assert_eq!(
            entries.iter().filter(|blur| **blur == HIDDEN_FRAME_BLUR_PX).count(),
            1,
            "на метке скрытого кадра {index} ровно один заполнитель скрытого кадра (без дыры и без дубля): {written:?}"
        );
        assert!(
            entries.iter().all(|blur| *blur > 0.0),
            "на метке скрытого кадра {index} нет живой чёткой картинки: {written:?}"
        );
    }
    let reveal: Vec<f32> = written
        .iter()
        .filter(|(index, _)| *index == hidden as i64)
        .map(|(_, blur)| *blur)
        .collect();
    assert_eq!(reveal, vec![0.0], "показанный кадр B записан чётко: {written:?}");
    continuity_rig::finish(&mut rig, &[epoch_b]);
}
