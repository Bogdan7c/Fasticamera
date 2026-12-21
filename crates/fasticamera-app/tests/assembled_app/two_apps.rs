//! Два приложения подряд в одном процессе не мешают друг другу.
//!
//! Приложение А собирается, доказывает, что живо (его сценарий записи дошёл до его же вывода, его журнал полон),
//! и останавливается так же, как закрытие Activity. Затем в том же процессе собирается приложение Б с другими
//! папками и конфигом. Если бы конфиг, журнал, вывод сценариев или файлы состояния жили в процессных глобалах,
//! Б увидел бы чужое: чужую модель в заголовке журнала, чужой план в отчёте, чужие файлы в своей папке.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use video_contract::PcmBitDepth;

use super::app::{AppSpec, LaunchedApp, launch_pc_app};
use super::config::ConfigSpec;
use super::gpu_lock::{lock_gpu, skip_if_gpu_missing};
use super::hevc::{ClipSize, HevcClip, generate_clip_sized};
use super::journal::{JournalFile, read_journals_when_complete};
use super::scratch::Scratch;
use super::video_file::{external_tools_missing, probe_audio_codec, probe_video_stream};

/// Сколько ждём итог сценария одного приложения.
const SCENARIO_TIMEOUT: Duration = Duration::from_secs(90);
/// Размер картинки записи (720p).
const RECORDING_SIZE: ClipSize = ClipSize {
    width: 1280,
    height: 720,
};

/// Что тест знает об одном отработавшем приложении.
struct FinishedApp {
    launched: LaunchedApp,
    report: Value,
    journals: Vec<JournalFile>,
}

/// Собирает приложение, запускает в нём запись `video-budget`, дожидается итога и останавливает его.
/// `None` — GPU недоступен и тест осознанно пропущен.
fn run_recording_app(
    label: &str,
    device_model: &str,
    plan_duration_ms: u64,
    wav_bit_depth: PcmBitDepth,
    clip: &Arc<HevcClip>,
) -> Option<FinishedApp> {
    let mut config = ConfigSpec::new(device_model);
    config.video_budget_plan["duration_ms"] = json!(plan_duration_ms);
    let mut launched = launch_pc_app(
        label,
        AppSpec {
            config,
            shell_refusal: None,
            clip: Arc::clone(clip),
            wav_bit_depth,
        },
    )
    .unwrap_or_else(|failed| panic!("приложение {label} собрано: {}", failed.error));
    if skip_if_gpu_missing(launched.gpu_failure()) {
        return None;
    }
    launched.show_screen();
    launched.start_scenario("video-budget");
    let report = launched.wait_scenario_result(SCENARIO_TIMEOUT);
    launched
        .shut_down()
        .unwrap_or_else(|reason| panic!("приложение {label} остановилось штатно: {reason}"));
    let journals = read_journals_when_complete(&launched.journal_directory);
    Some(FinishedApp {
        launched,
        report,
        journals,
    })
}

/// Все файлы каталога (рекурсивно): относительный путь → содержимое. Так видно, что чужая папка не изменилась.
fn directory_contents(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, directory: &Path, found: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(directory).expect("каталог читается") {
            let path = entry.expect("запись каталога").path();
            if path.is_dir() {
                walk(root, &path, found);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .expect("путь внутри каталога")
                    .to_string_lossy()
                    .into_owned();
                found.insert(relative, std::fs::read(&path).expect("файл читается"));
            }
        }
    }
    let mut found = BTreeMap::new();
    walk(root, root, &mut found);
    found
}

/// Проверки одного приложения, общие для А и Б: оно живо и его след состоит только из его собственных данных.
fn assert_app_is_alive_and_its_own(
    finished: &FinishedApp,
    device_model: &str,
    plan_duration_ms: u64,
    expected_audio_codec: &str,
) {
    let report = &finished.report;
    assert_eq!(
        report["status"], "passed",
        "сценарий приложения {device_model} прошёл: {report}"
    );
    assert_eq!(
        report["report"]["plan"]["duration_ms"], plan_duration_ms,
        "отчёт несёт план из конфига именно этого приложения: {report}"
    );
    assert_eq!(finished.journals.len(), 1, "одна запись — один журнал");
    let journal = &finished.journals[0];
    assert_eq!(
        journal.header()["device"]["model"],
        device_model,
        "заголовок журнала подписан моделью из конфига этого приложения"
    );
    assert!(journal.path.starts_with(&finished.launched.journal_directory));
    assert!(
        !journal.camera_frame_numbers().is_empty(),
        "журнал видел кадры камеры этого приложения"
    );
    let files = finished.launched.handles.recorder.files();
    assert_eq!(files.len(), 1, "{files:?}");
    assert!(
        files[0].starts_with(&finished.launched.video_directory),
        "запись лежит в папке этого приложения"
    );
    let video = probe_video_stream(&files[0]);
    assert!(video.decoded_frames > 0, "файл этого приложения содержит кадры");
    // Звук файла следует настройке именно этого приложения (она лежала в его `settings.json`).
    assert_eq!(
        probe_audio_codec(&files[0]),
        expected_audio_codec,
        "разрядность WAV взята из настроек этого приложения"
    );
    // Кэш пайплайнов пишет само приложение (не тест): он появился в папке этого приложения.
    let state = directory_contents(&finished.launched.app_directory);
    assert!(
        state.contains_key("pipeline_cache.bin"),
        "приложение записало кэш пайплайнов в свою папку: {:?}",
        state.keys()
    );
}

#[test]
fn second_app_assembled_after_the_first_in_one_process_does_not_see_its_config_journal_or_files() {
    if let Some(reason) = external_tools_missing() {
        eprintln!("SKIP: {reason}");
        return;
    }
    let _gpu = lock_gpu();
    let clip_directory = Scratch::new("clip");
    let clip = Arc::new(generate_clip_sized(clip_directory.path(), RECORDING_SIZE).expect("клип HEVC собран ffmpeg"));

    // Приложение А: собрано, живо, остановлено.
    let Some(first) = run_recording_app("two-apps-a", "pc-app-A", 2_000, PcmBitDepth::Bits16, &clip) else {
        return;
    };
    assert_app_is_alive_and_its_own(&first, "pc-app-A", 2_000, "pcm_s16le");
    let first_state_after_stop = [
        directory_contents(&first.launched.app_directory),
        directory_contents(&first.launched.journal_directory),
        directory_contents(&first.launched.video_directory),
    ];

    // Приложение Б: другие папки, другая модель, другая длина записи; собирается в том же процессе после А.
    let Some(second) = run_recording_app("two-apps-b", "pc-app-B", 2_500, PcmBitDepth::Bits24, &clip) else {
        return;
    };
    assert_app_is_alive_and_its_own(&second, "pc-app-B", 2_500, "pcm_s24le");

    // Папки разные, и в папке Б нет ничего, что принадлежит А (и наоборот).
    assert_ne!(first.launched.app_directory, second.launched.app_directory);
    assert_ne!(first.launched.journal_directory, second.launched.journal_directory);
    assert_ne!(first.launched.video_directory, second.launched.video_directory);
    for journal in &second.journals {
        assert!(
            !journal.path.starts_with(&first.launched.journal_directory),
            "журнал Б не лёг в папку А: {}",
            journal.path.display()
        );
        assert!(
            journal.lines.iter().all(|line| line["device"]["model"] != "pc-app-A"),
            "в журнале Б нет заголовка с моделью А"
        );
    }
    assert!(
        first
            .journals
            .iter()
            .all(|journal| journal.lines.iter().all(|line| line["device"]["model"] != "pc-app-B")),
        "в журнале А нет модели Б"
    );

    // Работа Б не тронула ни одного файла А: ни настроек, ни кэша пайплайнов, ни журнала, ни видео.
    let first_state_after_second_app = [
        directory_contents(&first.launched.app_directory),
        directory_contents(&first.launched.journal_directory),
        directory_contents(&first.launched.video_directory),
    ];
    assert_eq!(
        first_state_after_stop, first_state_after_second_app,
        "папки приложения А не изменились, пока работало приложение Б"
    );

    // Итог сценария Б пришёл только на вывод Б: у А после его итога больше ничего нет.
    assert!(
        first.launched.handles.output.try_result().is_none(),
        "вывод сценариев А не получил итог Б"
    );
    assert!(
        second.launched.handles.output.try_result().is_none(),
        "у Б ровно один итог — его собственный (прочитан выше)"
    );
}
