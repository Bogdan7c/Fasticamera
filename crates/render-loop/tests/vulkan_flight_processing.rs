//! Обработка и поток в «чёрном ящике» на настоящем `VulkanDisplayBackend` (RADV, headless): flight-recorder 04,
//! слой «Обработка и зум» (`processing_params`, `stream_change`) и событие основы `processing_params_failed`; смена
//! объектива в слое «Denoise & Motion» (`denoise_reset` с причиной запроса).
//!
//! Что доказывается (наблюдаемый итог, а не вызов):
//! * `processing_params` пишется на каждый пересчёт параметров (число записей = счётчику `params_resolved`); смена белой
//!   посреди прогона даёт запись с `changed = [white]` и НОВЫМИ значениями белой и усилений баланса; смена основы тона
//!   (`SetToneBase`) даёт `changed = [tone_base]`;
//! * переворот камеры: уход потока — одна запись `stream_inactive`, первый кадр фронтальной камеры — `new_passport` с
//!   новым поколением и камерой `1`; шумодав на этом кадре называет причину `lens_changed` (запрос, сохранённый для
//!   кадра), а не `stream_restarted`, которую считает старый счётчик;
//! * слой «Обработка и зум» выключен — его записей нет.

#![cfg(not(target_os = "android"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "в интеграционных тестах падение сигнализирует о провале"
)]

mod denoise_rig;
mod flight_journal_rig;
mod flight_summary_rig;
mod lens_flip_rig;
mod support;
mod video_path_rig;
mod viewfinder_rig;
mod vulkan_support;

use std::sync::{Arc, Mutex};

use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_contract::geometry::{PixelSize, SensorOrientation};
use camera_contract::ids::LensFacing;
use camera_contract::viewfinder_crop::CropAspect;
use camera_contract::white::{WhiteDirective, WhiteTransition};
use camera_contract::zoom::{ZoomFraming, ZoomRatio};
use flight_journal_rig::{JournalFile, JournalProbe};
use flight_summary_rig::{Geometry, Scene, SummaryStand, bench_config};
use frame_journal::{JournalConfig, JournalDesired, JournalLayer, LayerSet};
use lens_flip_rig::{
    BACK_SIZE, BullseyeImporter, DISPLAY_SIZE, ENCODER_EXTENT, FRONT_SIZE, InspectLog, InspectingHeadlessSink,
    lens_catalog, offer_with_noise, passport_for, render_config, timing_at,
};
use raw_frame_stream::{RawFrameStream, RawFrameStreamConfig};
use render_loop::backend::DisplayBackend;
use render_loop::viewfinder::{
    FramingCrop, FramingDestination, VideoArmSpec, VideoProbeChainMode, VideoProbeColorMode, ViewfinderCommand,
    ViewfinderCommandOutcome, ViewfinderFraming,
};
use render_loop::vulkan_backend::VIDEO_ENCODER_LANES;
use serde_json::Value;
use support::{Journal, fake_surface};
use video_contract::VideoFps;
use video_path_rig::RenderWithVideoSteps as _;
use video_path_rig::{START_AT_ANY_FRAME, arm_and_attach_sink, arm_spec};
use viewfinder_rig::{GRAY_TS, MANUAL_KELVIN, Returned};
use vulkan_support::{assert_presented_or_skipped, headless_camera_backend_with_white_or_skip, held_white};

fn probe_with(label: &str, layers: LayerSet) -> JournalProbe {
    JournalProbe::recording_with(
        label,
        JournalDesired::enabled(layers),
        JournalConfig {
            processing_queue_capacity: 4096,
            ..JournalProbe::quick_config()
        },
    )
}

fn mid_grey() -> viewfinder_rig::CellValues {
    viewfinder_rig::CellValues {
        red: 300,
        green: 300,
        blue: 300,
    }
}

fn white_of(kelvin: f64) -> WhiteDirective {
    WhiteDirective {
        white: WhiteBalanceSetting {
            temperature: ColorTemperature::from_kelvin(kelvin).expect("температура"),
            tint: Tint::NEUTRAL,
        },
        transition: WhiteTransition::Immediate,
        request: None,
        from_answer: None,
    }
}

fn seq_of(record: &Value) -> u64 {
    record["seq"].as_u64().expect("seq")
}

fn changed_of(record: &Value) -> Vec<&str> {
    record["changed"]
        .as_array()
        .expect("changed — массив")
        .iter()
        .map(|name| name.as_str().expect("имя входа"))
        .collect()
}

/// Прогон «кадры; смена белой; кадры; смена основы тона; кадры» на стенде с видео-шагами.
struct ParamsRun {
    file: JournalFile,
    params_resolved: u64,
    /// Номер кадра (с нуля), перед которым опубликована новая белая / команда основы тона.
    white_change_frame: usize,
    tone_change_frame: usize,
}

fn play_params_run(layers: LayerSet) -> Option<ParamsRun> {
    let probe = probe_with("flight-processing-params", layers);
    let white = held_white(MANUAL_KELVIN);
    let mut stand = SummaryStand::start_with_white(
        probe.sink(),
        vec![Scene::flat(mid_grey())],
        |_| 0,
        Geometry::DEFAULT,
        bench_config(),
        white.clone(),
    )?;
    stand.deliver_frames(6);
    let white_change_frame = 6;
    white.directives.publish(white_of(3000.0));
    stand.deliver_frames(6);
    let tone_change_frame = 12;
    assert_eq!(
        stand
            .backend
            .apply_viewfinder_command(ViewfinderCommand::SetToneBase(look_contract::ToneBaseModel::Aces)),
        ViewfinderCommandOutcome::Applied
    );
    stand.deliver_frames(6);
    stand.wake_until_idle();
    let params_resolved = stand
        .backend
        .diagnostics()
        .viewfinder
        .expect("vf")
        .counters
        .params_resolved;
    stand.finish();
    Some(ParamsRun {
        file: probe.finish(),
        params_resolved,
        white_change_frame,
        tone_change_frame,
    })
}

#[test]
fn a_white_change_and_a_tone_base_change_each_give_a_params_record_with_the_new_values_and_the_count_matches() {
    let layers = LayerSet::empty().with(JournalLayer::ProcessingZoom);
    let Some(run) = play_params_run(layers) else {
        return;
    };
    let params = run.file.of_kind("processing_params");
    assert_eq!(
        params.len() as u64,
        run.params_resolved,
        "записей параметров столько же, сколько пересчётов: {params:?}"
    );
    assert_eq!(
        params.len(),
        3,
        "первый кадр потока, смена белой, смена основы тона: {params:?}"
    );
    // Первый пересчёт потока.
    assert_eq!(changed_of(params[0]), vec!["stream"]);
    assert_eq!(params[0]["cause"], "resolved");
    assert!(
        params.iter().all(|record| record["cause"] == "resolved"),
        "файл начат до потока, повторов состояния нет: {params:?}"
    );
    // Смена белой: изменился ровно один вход, значения новые.
    assert_eq!(changed_of(params[1]), vec!["white"]);
    let (before, after) = (params[0], params[1]);
    assert_ne!(before["white_xy"], after["white_xy"], "белая в записи — новая");
    assert_ne!(
        before["wb_gains"], after["wb_gains"],
        "усиления баланса пересчитаны под новую белую"
    );
    let steps = run.file.of_kind("video_step");
    let seq_of_frame = |index: usize| seq_of(steps[index]);
    assert!(
        seq_of(after) >= seq_of_frame(run.white_change_frame),
        "запись смены белой не раньше кадра, перед которым белая опубликована"
    );
    assert!(
        seq_of(after) <= seq_of_frame(run.white_change_frame + 2),
        "и на ближайших кадрах: {} против кадра {}",
        seq_of(after),
        seq_of_frame(run.white_change_frame)
    );
    // Смена основы тона.
    assert_eq!(changed_of(params[2]), vec!["tone_base"]);
    assert_eq!(params[0]["tone_base"], "agx", "основа по умолчанию — AgX");
    assert_eq!(params[2]["tone_base"], "aces");
    assert_eq!(params[2]["white_xy"], after["white_xy"], "белая осталась прежней");
    assert!(
        seq_of(params[2]) >= seq_of_frame(run.tone_change_frame)
            && seq_of(params[2]) <= seq_of_frame(run.tone_change_frame + 2)
    );
    // Значения записи — настоящие параметры, а не заглушки.
    for record in &params {
        assert_eq!(record["black"].as_array().expect("чёрный по 4 каналам").len(), 4);
        assert!(
            record["white_level"].as_f64().is_some_and(|level| level > 100.0),
            "{record}"
        );
        assert_eq!(record["ccm"].as_array().expect("матрица 3×3").len(), 9);
        assert_eq!(record["output_profile"], "srgb");
        assert_eq!(record["exposure_gain"].as_f64(), Some(1.0));
    }
}

#[test]
fn with_the_processing_layer_off_there_are_no_params_records_but_the_run_still_counts_its_resolves() {
    let Some(run) = play_params_run(LayerSet::empty().with(JournalLayer::Denoise)) else {
        return;
    };
    assert!(run.file.of_kind("processing_params").is_empty());
    assert!(run.file.of_kind("zoom_plan").is_empty());
    assert!(run.file.of_kind("stream_change").is_empty());
    assert!(run.params_resolved >= 3, "пересчёты были: {}", run.params_resolved);
    assert!(
        !run.file.of_kind("denoise_frame").is_empty(),
        "соседний слой включён — его записи на месте"
    );
}

fn unified_60() -> VideoArmSpec {
    arm_spec(
        ENCODER_EXTENT,
        VideoProbeColorMode::Sdr8,
        VideoFps::Fps60,
        VideoProbeChainMode::UnifiedVideoIsp,
    )
}

fn zoom_framing(facing: LensFacing) -> ViewfinderCommand {
    ViewfinderCommand::SetFraming(ViewfinderFraming {
        crop: FramingCrop::Zoom(ZoomFraming {
            aspect: CropAspect::LongToShort { long: 16, short: 9 },
            facing,
            ratio: ZoomRatio::ONE,
            catalog: lens_catalog(),
        }),
        destination: FramingDestination::Configured,
    })
}

/// Что вернул переворот: журнал и диагностика видоискателя к концу фронтальных кадров.
struct FlipRun {
    file: JournalFile,
    last_reset_cause: Option<denoise_model::MemoryResetCause>,
}

/// Переворот «задняя (`BACK_SIZE`) → простой → фронтальная (`front_size`)».
fn play_flip(front_size: PixelSize) -> Option<FlipRun> {
    let probe = probe_with(
        "flight-processing-flip",
        LayerSet::empty()
            .with(JournalLayer::Denoise)
            .with(JournalLayer::ProcessingZoom),
    );
    let stream = RawFrameStream::new(RawFrameStreamConfig {
        viewfinder_pacing: raw_frame_stream::ViewfinderPacing::LatestWins,
        snapshot_ring_max_frames: 0,
        ..RawFrameStreamConfig::default()
    });
    let motion = denoise_rig::FakeMotionSource::new(true);
    let mut backend = headless_camera_backend_with_white_or_skip(
        &render_config(),
        stream.viewfinder(),
        Box::new(|context| Ok(Box::new(BullseyeImporter::new(context.clone())))),
        held_white(MANUAL_KELVIN),
    )?;
    backend = backend
        .with_journal(probe.sink())
        .with_denoise_runtime(denoise_rig::test_denoise_runtime(Some(Arc::clone(&motion) as _)));
    let surface_log = Arc::new(Journal::default());
    backend
        .attach(fake_surface(&surface_log, 20), DISPLAY_SIZE)
        .expect("surface");
    let back = Arc::new(passport_for("2", BACK_SIZE, SensorOrientation::Degrees90));
    let mut epoch = stream.producer().begin_stream(back).epoch;
    let returned = Arc::new(Returned::default());
    let log = Arc::new(Mutex::new(InspectLog::default()));
    let sink = Box::new(InspectingHeadlessSink::new(
        backend.context(),
        VIDEO_ENCODER_LANES,
        ENCODER_EXTENT,
        Arc::clone(&log),
    ));
    arm_and_attach_sink(&mut backend, unified_60(), sink, START_AT_ANY_FRAME);
    assert_eq!(
        backend.apply_viewfinder_command(zoom_framing(LensFacing::Back)),
        ViewfinderCommandOutcome::Applied
    );

    let mut frame_index = 0_u64;
    let mut sequence = 1_i64;
    let mut now_ns = GRAY_TS;
    let mut tick = |backend: &mut render_loop::vulkan_backend::VulkanDisplayBackend,
                    offer: Option<(&RawFrameStream, _)>| {
        now_ns += 16_666_667;
        motion.push_zero_gyro_up_to(now_ns);
        if let Some((stream, epoch)) = offer {
            offer_with_noise(stream, epoch, now_ns - 20_000_000, sequence, &returned);
            sequence += 1;
        }
        assert_presented_or_skipped(
            backend.render_with_video_steps_at_presentation_time(timing_at(frame_index, now_ns)),
        );
        viewfinder_rig::flush_encoder_presents(backend, now_ns);
        frame_index += 1;
    };

    // 1. Живые кадры задней камеры.
    for _ in 0..8 {
        tick(&mut backend, Some((&stream, epoch)));
    }
    // 2. Задняя закрыта: простой потока (много тиков подряд).
    stream.producer().end_stream(epoch);
    for _ in 0..15 {
        tick(&mut backend, None);
    }
    // 3. Открыта фронтальная (другой сенсор, 270°).
    assert_eq!(
        backend.apply_viewfinder_command(zoom_framing(LensFacing::Front)),
        ViewfinderCommandOutcome::Applied
    );
    let front = Arc::new(passport_for("1", front_size, SensorOrientation::Degrees270));
    epoch = stream.producer().begin_stream(front).epoch;
    for _ in 0..8 {
        tick(&mut backend, Some((&stream, epoch)));
    }
    let diagnostics = backend.diagnostics().viewfinder.expect("vf");
    stream.producer().end_stream(epoch);
    for _ in 0..4 {
        tick(&mut backend, None);
    }
    video_path_rig::disarm_and_settle(&mut backend);
    assert!(backend.detach().is_some());
    let file = probe.finish();

    Some(FlipRun {
        file,
        last_reset_cause: diagnostics.denoise.last_reset_cause,
    })
}

fn assert_stream_changes_of_a_flip(file: &JournalFile) -> u64 {
    let changes = file.of_kind("stream_change");
    let inactive: Vec<_> = changes
        .iter()
        .filter(|change| change["cause"] == "stream_inactive")
        .collect();
    assert_eq!(
        inactive.len(),
        2,
        "две паузы потока (между камерами и в конце прогона), а не по записи на каждый из 15 тиков простоя: {changes:?}"
    );
    assert!(
        inactive
            .iter()
            .all(|change| change.get("seq").is_none() && change.get("camera").is_none())
    );
    let started: Vec<_> = changes
        .iter()
        .filter(|change| change["cause"] == "new_passport")
        .collect();
    assert_eq!(started.len(), 2, "паспорт задней и паспорт фронтальной: {changes:?}");
    assert_eq!(started[0]["camera"], "2");
    assert_eq!(started[1]["camera"], "1");
    assert!(started[1]["generation"].as_u64() > started[0]["generation"].as_u64());
    // Смена потока сохраняется: каждый новый поток даёт свою запись параметров с причиной `resolved` и входом `stream`
    // (повтор состояния её не заменяет и не дублирует).
    let stream_params: Vec<_> = file
        .of_kind("processing_params")
        .into_iter()
        .filter(|record| changed_of(record).contains(&"stream"))
        .collect();
    assert_eq!(stream_params.len(), 2, "задняя и фронтальная: {stream_params:?}");
    assert!(stream_params.iter().all(|record| record["cause"] == "resolved"));
    assert!(
        file.of_kind("processing_params")
            .iter()
            .all(|record| record["cause"] == "resolved"),
        "повторов состояния в этом файле нет: файл начат до потока"
    );
    started[1]["seq"].as_u64().expect("первый кадр фронтальной")
}

/// Событие сброса и запись шумодава на первом кадре фронтальной камеры.
fn reset_on_first_front_frame(file: &JournalFile, first_front_seq: u64) -> (&Value, &Value) {
    let reset = file
        .events("denoise_reset")
        .into_iter()
        .find(|event| seq_of(event) == first_front_seq)
        .unwrap_or_else(|| panic!("шумодав не перезапущен на первом кадре фронтальной ({first_front_seq})"));
    let frame = file
        .of_kind("denoise_frame")
        .into_iter()
        .find(|record| seq_of(record) == first_front_seq)
        .expect("запись шумодава на первом кадре фронтальной");
    assert_eq!(frame["outcome"], "restarted");
    (reset, frame)
}

#[test]
fn a_lens_flip_to_a_sensor_of_the_same_size_names_the_request_kept_for_the_frame_not_the_counters_cause() {
    let Some(run) = play_flip(BACK_SIZE) else {
        return;
    };
    let first_front_seq = assert_stream_changes_of_a_flip(&run.file);
    let (reset, frame) = reset_on_first_front_frame(&run.file, first_front_seq);
    // Учёт памяти помнит первый запрос ПЕРЕД кадром (перезапуск потока) и прячет за ним смену объектива; журнал берёт
    // запрос, оставленный проходом для самого кадра, — смену объектива (E37).
    assert_eq!(
        run.last_reset_cause,
        Some(denoise_model::MemoryResetCause::StreamRestarted)
    );
    assert_eq!(reset["cause"], "lens_changed", "{reset}");
    assert_eq!(frame["restart"]["cause"], "lens_changed", "{frame}");
}

#[test]
fn a_lens_flip_to_a_sensor_of_another_size_names_the_recreated_denoiser_as_the_cause() {
    let Some(run) = play_flip(FRONT_SIZE) else {
        return;
    };
    let first_front_seq = assert_stream_changes_of_a_flip(&run.file);
    let (reset, frame) = reset_on_first_front_frame(&run.file, first_front_seq);
    // Другой размер кадра: шумодав пересоздан, и пустая память — следствие пересоздания, а не просьбы о сбросе.
    assert_eq!(reset["reason"], "first_frame", "{reset}");
    assert_eq!(reset["cause"], "recreated_new_extent", "{reset}");
    assert_eq!(frame["restart"]["cause"], "recreated_new_extent", "{frame}");
}

#[test]
fn frames_before_any_metadata_are_dropped_with_a_base_event_per_dropped_frame_and_no_params_record() {
    // Слой «Обработка и зум» выключен: событие сбоя — основа и пишется всё равно.
    let probe = probe_with("flight-processing-no-metadata", LayerSet::empty());
    let Some(mut stand) = SummaryStand::start_configured(
        probe.sink(),
        vec![Scene::flat(mid_grey())],
        |_| 0,
        Geometry::DEFAULT,
        bench_config(),
    ) else {
        return;
    };
    // Первые кадры потока приходят без метаданных: подсказок цвета в потоке ещё не было, параметров нет.
    for _ in 0..2 {
        stand.deliver_next_frame_without_metadata();
    }
    stand.deliver_frames(4);
    let counters = stand.backend.diagnostics().viewfinder.expect("vf").counters;
    stand.finish();
    let file = probe.finish();

    let failed = file.events("processing_params_failed");
    assert_eq!(
        failed.len() as u64,
        counters.frames_dropped_no_params,
        "по событию на каждый кадр, потерянный без параметров: {failed:?}"
    );
    assert!(!failed.is_empty(), "кадры без метаданных были: {counters:?}");
    assert!(
        failed
            .iter()
            .all(|event| event["reason"] == "no_metadata_yet" && event["effect"] == "frame_dropped")
    );
    // Кадры, потерянные без параметров, шага видео не получили: события лежат на кадрах без `video_step`.
    let step_seqs: Vec<u64> = file.of_kind("video_step").iter().map(|step| seq_of(step)).collect();
    assert!(
        failed.iter().all(|event| !step_seqs.contains(&seq_of(event))),
        "{failed:?} против {step_seqs:?}"
    );
    assert_eq!(step_seqs.len(), 4, "а кадры с метаданными прошли: {step_seqs:?}");
}
