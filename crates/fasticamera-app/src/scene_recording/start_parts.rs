//! Сборка входов старта сцены: заголовок журнала, окружение манифеста и части конфигурации. Здесь нет ввода-вывода
//! и решений о порядке — порядок старта держит `start`.

use camera_android::FullResultCopyMode;
use frame_journal::record::SceneJournalId;
use frame_journal::{SceneJournalStart, SettingsSnapshot};
use raw_series::RecordingEnvironment;
use raw_series::scene::SceneStream;
use raw_series_recorder::{ConfigSnapshot, SceneRecorderConfig};

use super::config::RawSceneSection;
use super::ports::{FullResultCopyPort, ScenePlatform};
use super::refusal::StartRefusal;
use super::start::SecondCamera;
use super::warm_up::{SceneFrameRate, WarmUpPlan};
use super::white::SceneWhite;
use crate::build_info::BuildInfo;
use crate::flight_recorder::{RecorderIdentity, RecordingJournal};

/// Строки манифеста сцены: сборка и телефон. Берутся у журнала (там уже собрана идентичность из конфига запуска);
/// журнала нет — честное «неизвестно», а не выдуманное значение.
pub(super) fn environment_of(journal: &RecordingJournal) -> (RecordingEnvironment, Option<String>) {
    let build = BuildInfo::current();
    let model = journal
        .identity()
        .map_or_else(|| "unknown".to_owned(), |identity| identity.device.model);
    let revision = build.git_revision.map(str::to_owned);
    let environment = RecordingEnvironment {
        app_build: format!(
            "fasticamera {} ({}, {}, raw-scene)",
            build.crate_version,
            revision.as_deref().unwrap_or("без ревизии"),
            build.abi
        ),
        device: model,
    };
    (environment, revision)
}

/// Вычисляет разгон сцены по правилу из конфига и входам платформы (FR94): частота кадров — основного потока
/// (`Main` есть у любой сцены), память шумодава — самая длинная по всем его силам.
///
/// Зовётся на старте сцены и при подсчёте готовности кнопки: показ «RAW · N s» до старта и настоящая сцена не
/// расходятся, потому что считают одним и тем же.
pub(super) fn plan_warm_up(config: &RawSceneSection, platform: &ScenePlatform) -> Result<WarmUpPlan, StartRefusal> {
    let rule = config.warm_up.rule()?;
    let budget = platform
        .streams
        .frame_budget(SceneStream::Main)
        .ok_or(StartRefusal::FrameRateUnknown)?;
    let frame_rate = SceneFrameRate::new(budget.frames_per_second)?;
    Ok(WarmUpPlan::compute(
        rule,
        frame_rate,
        platform.denoise_memory.longest_memory(),
    )?)
}

/// Конфиг рекордера ЭТОЙ сцены: общий конфиг приложения с вписанной вычисленной длиной разгона. Свой экземпляр на
/// каждую сцену: разгон одной сцены не должен влиять на следующую (частота кадров у неё может быть другой).
pub(super) fn recorder_config_for(config: &RawSceneSection, warm_up: &WarmUpPlan) -> SceneRecorderConfig {
    SceneRecorderConfig {
        warm_up_ms: warm_up.duration_ms(),
        ..config.recorder.clone()
    }
}

/// Заголовок журнала сцены: кто пишет, окружение на старте и пара чисел, по которым журнал отличают от видео.
pub(super) fn journal_start_of(
    identity: &RecorderIdentity,
    journal: &RecordingJournal,
    journal_id: SceneJournalId,
    directory: &std::path::Path,
    config: &RawSceneSection,
    warm_up: &WarmUpPlan,
    second_camera: SecondCamera,
) -> SceneJournalStart {
    let environment = journal.start_environment();
    SceneJournalStart {
        app: identity.app.clone(),
        device: identity.device.clone(),
        settings: SettingsSnapshot::new()
            .with_text("mode", "raw_scene")
            // Порог, с которым сверяют `denoise_align.model_f_ratio` (параметр совмещения, а не настройка владельца).
            .with_real("denoise_model_f_threshold", motion_vulkan::inline_model_f_threshold())
            // Те же ключи, что у видеозаписи (`settings_snapshot_of`), в пределах того, что у сцены есть: у сцены нет
            // профиля видео (кодера, битрейта, носителя), а частота потока и вторая камера — есть. Остальные настройки —
            // записью `settings_state` (E137).
            .with_number("capture_fps", i64::from(warm_up.frame_rate().frames_per_second()))
            .with_flag("dual_cam", second_camera == SecondCamera::Include)
            // Разгон: вычисленная длина, причина, входы и правило — по ним видно, почему он такой (FR94).
            .with_number("warm_up_ms", i64::from(warm_up.duration_ms()))
            .with_text("warm_up_reason", warm_up.reason().as_str())
            .with_number(
                "warm_up_frame_rate_hz",
                i64::from(warm_up.frame_rate().frames_per_second()),
            )
            .with_number(
                "warm_up_denoise_memory_frames",
                i64::from(warm_up.denoise_memory().frames()),
            )
            .with_number("warm_up_min_ms", i64::from(warm_up.rule().min_ms()))
            .with_number(
                "warm_up_denoise_margin_frames",
                i64::from(warm_up.rule().denoise_margin_frames()),
            )
            .with_number(
                "scene_limit_bytes",
                i64::try_from(config.recorder.scene_limit_bytes).unwrap_or(i64::MAX),
            ),
        thermal_at_start: environment.thermal_at_start,
        power_at_start: environment.power_at_start,
        performance_hint: environment.performance_hint,
        scene_id: journal_id,
        scene_directory: directory.to_path_buf(),
    }
}

/// Части конфигурации сцены: то, что даёт платформа, плюс белое (вход порта, FR86).
pub(super) fn config_snapshots_with_white(
    mut platform_parts: Vec<ConfigSnapshot>,
    white: &SceneWhite,
) -> Result<Vec<ConfigSnapshot>, StartRefusal> {
    let white_part = white
        .to_snapshot()
        .map_err(|error| StartRefusal::WhiteEncoding(error.to_string()))?;
    platform_parts.push(white_part);
    Ok(platform_parts)
}

/// Выключатель копии полного ответа, который выключается сам при любом выходе из старта или конца сцены.
///
/// Копия дорога, поэтому живёт ровно столько, сколько сцена; страж гарантирует «выключено» и на отказе, и на
/// панике, и на нормальном конце.
pub(super) struct CopyGuard {
    port: std::sync::Arc<dyn FullResultCopyPort>,
}

impl CopyGuard {
    /// Включает копию и возвращает стража, выключающего её.
    pub(super) fn switch_on(port: std::sync::Arc<dyn FullResultCopyPort>) -> Self {
        port.set_mode(FullResultCopyMode::On);
        Self { port }
    }
}

impl Drop for CopyGuard {
    fn drop(&mut self) {
        self.port.set_mode(FullResultCopyMode::Off);
    }
}
