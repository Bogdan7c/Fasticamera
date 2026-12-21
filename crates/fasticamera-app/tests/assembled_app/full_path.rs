//! Полный путь на собранном приложении: камера открыта → кадр обработан GPU ISP → кадр показан → запись дала файл.
//! Платформа — ПК без необязательных частей (вторая камера, части RAW-сцены, подсказки производительности).

use std::sync::Arc;
use std::time::Duration;

use super::app::{AppSpec, launch_pc_app};
use super::calls::names;
use super::config::ConfigSpec;
use super::gpu_lock::{lock_gpu, skip_if_gpu_missing};
use super::hevc::{ClipSize, generate_clip_sized};
use super::journal::read_journals_when_complete;
use super::scratch::Scratch;
use shell_contract::video_recorder::VideoAudioTrackSpec;
use video_contract::PcmBitDepth;

use super::video_file::{external_tools_missing, probe_video_stream};

/// Сколько ждём итог сценария: подготовка экрана, 2 секунды записи, остановка, разбор.
const SCENARIO_TIMEOUT: Duration = Duration::from_secs(90);
/// Размер картинки записи плана `video-budget` (720p, альбомная).
const RECORDING_SIZE: ClipSize = ClipSize {
    width: 1280,
    height: 720,
};
/// Меньше кадров за две секунды записи 30 к/с означало бы потерю половины потока.
const MIN_RECORDED_FRAMES: u64 = 30;

#[test]
fn camera_frame_goes_through_gpu_to_screen_and_recorded_file_with_absent_optional_parts() {
    if let Some(reason) = external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _gpu = lock_gpu();
    let clip_directory = Scratch::new("clip");
    let clip = Arc::new(generate_clip_sized(clip_directory.path(), RECORDING_SIZE).expect("клип HEVC собран ffmpeg"));
    let mut app = launch_pc_app(
        "full-path",
        AppSpec {
            config: ConfigSpec::new("pc-full-path"),
            shell_refusal: None,
            clip,
            wav_bit_depth: PcmBitDepth::Bits24,
        },
    )
    .unwrap_or_else(|failed| panic!("общая сборка собрала приложение из ПК-платформы: {}", failed.error));
    if skip_if_gpu_missing(app.gpu_failure()) {
        return;
    }

    app.show_screen();
    app.start_scenario("video-budget");
    let report = app.wait_scenario_result(SCENARIO_TIMEOUT);
    app.shut_down().expect("приложение остановилось штатно");

    // 1. Сценарий записи видео прошёл в самом приложении (его нажатия и проверки, а не вызовы рекордера из теста).
    assert_eq!(report["scenario"], "video-budget", "{report}");
    assert_eq!(report["status"], "passed", "сценарий не прошёл: {report}");
    assert_eq!(report["report"]["violations"], serde_json::json!([]), "{report}");

    // 2. Кадры дошли до GPU-обработки и кодера: движок сложил кадры для записи.
    let frames_composed = report["report"]["losses"]["frames_composed"]
        .as_u64()
        .expect("счётчик кадров");
    assert!(frames_composed > 0, "кадры записи прошли GPU: {report}");
    assert_eq!(report["report"]["losses"]["frames_lost"], 0, "{report}");

    // 3. Камера открыта сборкой через платформу, и платформа отдала приложению кадры.
    assert_eq!(app.handles.calls.count(names::CAMERA_BACKEND_PARTS), 1);
    assert_eq!(app.handles.display.opens_requested(), 1);
    assert!(
        app.handles.operator.frames_offered() > 0,
        "камера доставила кадры в поток приложения"
    );
    assert!(
        app.handles.operator.frames_returned() > 0,
        "потребители приложения отпустили кадры назад камере (кадр обработан и освобождён)"
    );
    assert!(
        matches!(
            app.handles.recorder.opened_audio_specs().as_slice(),
            [VideoAudioTrackSpec::ExternalMovLpcm { .. }]
        ),
        "запись шла путём Rust-муксера `.mov` (внешний звук WAV/LPCM)"
    );
    assert!(
        app.handles.recorder.packets_emitted() >= MIN_RECORDED_FRAMES,
        "кодер выдал муксеру кадры записи"
    );

    // 4. Запись дала настоящий файл: контейнер читается, кадры декодируются.
    let recorded_files = app.handles.recorder.files();
    assert_eq!(recorded_files.len(), 1, "одна запись — один файл: {recorded_files:?}");
    let recorded_uris = report["report"]["recorded_uris"].as_array().expect("список записей");
    assert_eq!(recorded_uris.len(), 1, "{report}");
    assert!(
        recorded_uris[0]
            .as_str()
            .expect("адрес")
            .ends_with(&recorded_files[0].to_string_lossy().into_owned()),
        "сценарий назвал тот же файл, что создал рекордер: {recorded_uris:?} против {recorded_files:?}"
    );
    let video = probe_video_stream(&recorded_files[0]);
    assert_eq!(
        (video.codec_name.as_str(), video.width, video.height),
        ("hevc", 1280, 720)
    );
    assert!(
        video.decoded_frames >= MIN_RECORDED_FRAMES,
        "в файле {} декодируемых кадров, ждали не меньше {MIN_RECORDED_FRAMES}",
        video.decoded_frames
    );

    // 5. Журнал приложения рассказал тот же путь: кадр камеры → шаг видео → показ на экране → пакет в файле.
    let journals = read_journals_when_complete(&app.journal_directory);
    assert_eq!(
        journals.len(),
        1,
        "одна запись — один журнал: {:?}",
        journals.iter().map(|file| &file.path).collect::<Vec<_>>()
    );
    let journal = &journals[0];
    assert_eq!(journal.header()["device"]["model"], "pc-full-path");
    assert_eq!(
        journal.header()["video"]["muxer_backend"],
        "rust_mov",
        "файл писал Rust-муксер продукта"
    );
    let camera_frames = journal.camera_frame_numbers();
    assert!(!camera_frames.is_empty(), "журнал видел кадры камеры");
    assert!(
        journal
            .of_kind("video_step")
            .iter()
            .any(|step| step["outcome"] == "submitted"),
        "GPU ISP отправил шаги видео"
    );
    assert!(
        !journal.of_kind("video_step_gpu").is_empty(),
        "GPU измерил шаги ISP видео"
    );
    assert!(
        !journal.of_kind("encoder_submit").is_empty(),
        "рендер отдал кадры поверхности кодера (цель записи принимала картинку)"
    );
    let shown = journal.shown_camera_frame_numbers();
    assert!(!shown.is_empty(), "экран показал хотя бы один кадр камеры");
    // Камера стенда нумерует кадры сквозь все потоки подряд: 1, 2, … по числу отданных. Показанный кадр обязан
    // быть одним из них — иначе экран показал то, чего камера не давала.
    let delivered_by_stand_camera = 1..=app.handles.operator.frames_offered();
    assert!(
        shown.iter().all(|seq| delivered_by_stand_camera.contains(seq)),
        "каждый показанный кадр отдан камерой стенда ({delivered_by_stand_camera:?}): {shown:?}"
    );
    // Журнал — окно записи с предысторией: кадр, пришедший до начала окна, может быть показан уже внутри него
    // (экран повторяет последний кадр, пока не придёт новый). Поэтому сверка с журналом — только для кадров
    // внутри окна его записей `camera_frame`; там каждый показанный кадр обязан быть записан.
    let first_journaled_frame = camera_frames.iter().min().copied().unwrap_or(u64::MAX);
    let last_journaled_frame = camera_frames.iter().max().copied().unwrap_or(0);
    let shown_inside_journal_window: Vec<u64> = shown
        .iter()
        .copied()
        .filter(|seq| (first_journaled_frame..=last_journaled_frame).contains(seq))
        .collect();
    assert!(
        !shown_inside_journal_window.is_empty(),
        "внутри окна журнала экран показал хотя бы один кадр: {shown:?} против {camera_frames:?}"
    );
    assert!(
        shown_inside_journal_window
            .iter()
            .all(|seq| camera_frames.contains(seq)),
        "каждый показанный кадр внутри окна журнала записан журналом как кадр камеры: \
         {shown_inside_journal_window:?} против {camera_frames:?}"
    );
    assert_eq!(
        journal.video_packets_written(),
        usize::try_from(video.packets).expect("число пакетов"),
        "журнал муксера и файл на диске согласны о числе видеопакетов"
    );
    // Звук микрофона дошёл до файла. Куски, «услышанные» до первого кадра записи, муксер по праву отбрасывает
    // как `dropped_negative_pts`, но это только начало записи, а не весь звук (так было, пока часы подставного
    // микрофона шли от сборки платформы, а не от открытия потока).
    let audio_written = journal.audio_packets("written");
    let audio_before_video = journal.audio_packets("dropped_negative_pts");
    assert!(
        audio_written > audio_before_video,
        "звуковых пакетов в файле больше, чем отброшенных до начала видео: записано {audio_written}, \
         отброшено {audio_before_video}"
    );
}
