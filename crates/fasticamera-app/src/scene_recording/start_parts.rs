//! Сборка входов старта сцены: заголовок журнала, окружение манифеста и части конфигурации. Здесь нет ввода-вывода
//! и решений о порядке — порядок старта держит `start`.

use camera_android::FullResultCopyMode;
use frame_journal::record::SceneJournalId;
use frame_journal::{SceneJournalStart, SettingsSnapshot};
use raw_series::RecordingEnvironment;
use raw_series_recorder::ConfigSnapshot;

use super::config::RawSceneSection;
use super::ports::FullResultCopyPort;
use super::refusal::StartRefusal;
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

/// Заголовок журнала сцены: кто пишет, окружение на старте и пара чисел, по которым журнал отличают от видео.
pub(super) fn journal_start_of(
    identity: &RecorderIdentity,
    journal: &RecordingJournal,
    journal_id: SceneJournalId,
    directory: &std::path::Path,
    config: &RawSceneSection,
) -> SceneJournalStart {
    let environment = journal.start_environment();
    SceneJournalStart {
        app: identity.app.clone(),
        device: identity.device.clone(),
        settings: SettingsSnapshot::new()
            .with_text("mode", "raw_scene")
            .with_number("warm_up_ms", i64::from(config.recorder.warm_up_ms))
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
