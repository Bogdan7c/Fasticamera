//! Заголовок журнала записи видео (`header`): что за приложение, телефон, формат файла и настройки на старте.
//!
//! Журнал не знает устройства систем: приложение собирает заголовок из того, что решено при старте записи
//! (профиль видео, параметры старта, выбранный муксер). Имя видеофайла берётся ПОЛНЫМ, с расширением, как оно
//! будет в `DCIM/Camera` — по нему инструмент на ПК находит видео. Пути и SAF-адреса в снимок настроек не
//! попадают: только вид носителя.

use std::path::Path;

use frame_journal::record::ThermalLevel;
use frame_journal::{RecordingJournalStart, RecordingMode, SettingsSnapshot, VideoInfo};
use serde::Serialize;
use shell_contract::video_recorder::VideoOutputTarget;
use video_contract::{ResolvedVideoProfile, StorageDestination};

use super::service_wiring::RecorderIdentity;
use crate::video_recording::RecordingStartParams;
use crate::video_recording::muxer_choice::FileMuxer;

/// Заглушка имени файла, если цель не называет его (так не бывает: у каждой цели есть имя; пишем явно, а не молчим).
const UNKNOWN_FILE_NAME: &str = "unknown";

/// Полное имя видеофайла цели (с расширением).
pub fn file_name_of(target: &VideoOutputTarget) -> String {
    match target {
        VideoOutputTarget::MediaStore { display_name, .. } | VideoOutputTarget::SafTree { display_name, .. } => {
            display_name.clone()
        }
        VideoOutputTarget::FilePath { path } => Path::new(path).file_name().map_or_else(
            || UNKNOWN_FILE_NAME.to_owned(),
            |name| name.to_string_lossy().into_owned(),
        ),
    }
}

/// Заголовок записи: профиль, параметры старта, выбранный муксер и имя файла, которое получит запись.
/// `thermal_at_start` — уровень нагрева на момент старта (`None` — показаний ещё не было, поле не пишется).
pub fn recording_start_of(
    identity: &RecorderIdentity,
    profile: &ResolvedVideoProfile,
    params: &RecordingStartParams,
    target: &VideoOutputTarget,
    thermal_at_start: Option<ThermalLevel>,
) -> RecordingJournalStart {
    let muxer = FileMuxer::choose(profile.container, params.audio_config.format, params.mp4_muxer);
    let (width, height) = profile.resolution.dimensions();
    RecordingJournalStart {
        app: identity.app.clone(),
        device: identity.device.clone(),
        mode: RecordingMode::Video,
        video: VideoInfo {
            file_name: file_name_of(target),
            container: container_name_of(muxer).to_owned(),
            muxer_backend: serde_name(&muxer.journal_backend()),
            width,
            height,
            fps: profile.output_fps.as_u32() as f32,
            codec: serde_name(&profile.codec),
            dynamic_range: serde_name(&profile.color),
            stabilization: serde_name(&profile.stabilization),
        },
        settings: settings_snapshot_of(profile, params),
        thermal_at_start,
    }
}

/// Контейнер файла по тому, какой муксер его реально пишет: Rust-муксер `.mov` кладёт QuickTime, остальные пути —
/// `.mp4`. Берётся от муксера, а не от контейнера профиля: несжатый звук даёт `.mov` независимо от профиля.
fn container_name_of(muxer: FileMuxer) -> &'static str {
    match muxer {
        FileMuxer::RustMov => "mov",
        FileMuxer::SystemMp4 | FileMuxer::RustMp4 => "mp4",
    }
}

/// Снимок настроек записи на старте: то, что влияет на разбор файла. Без путей и адресов носителя.
fn settings_snapshot_of(profile: &ResolvedVideoProfile, params: &RecordingStartParams) -> SettingsSnapshot {
    SettingsSnapshot::new()
        .with_number("capture_fps", i64::from(profile.capture_fps.as_u32()))
        .with_number("orientation_hint_degrees", i64::from(params.orientation_hint_degrees))
        .with_number("bitrate_kbps", i64::from(profile.bitrate_kbps.as_bps() / 1000))
        .with_text("bitrate_preset", &serde_name(&profile.effective_bitrate_preset))
        .with_text("horizon_behavior", &serde_name(&profile.horizon_behavior))
        .with_text("view_assist", &serde_name(&profile.view_assist))
        .with_text("audio_pipeline", &serde_name(&profile.audio_pipeline))
        .with_text("audio_format", &serde_name(&params.audio_config.format))
        .with_flag("records_audio", profile.records_audio)
        .with_flag("dual_cam", profile.dual_cam.is_enabled())
        .with_flag("bypass_look_and_tone_base", profile.bypass_look_and_tone_base)
        .with_text("mp4_muxer", &serde_name(&params.mp4_muxer))
        .with_text("storage", storage_kind_of(&params.destination))
}

/// Вид носителя без адреса папки.
fn storage_kind_of(destination: &StorageDestination) -> &'static str {
    match destination {
        StorageDestination::DefaultMediaStore => "media_store",
        StorageDestination::CustomSafFolder(_) => "saf_folder",
        StorageDestination::UsbOtgSaf(_) => "usb_otg_saf",
    }
}

/// Имя значения в `snake_case`, как оно записано в serde-словаре типа. Не строка (составное значение) — `Debug`:
/// заголовок не должен терять поле из-за формы значения.
fn serde_name<T: Serialize + std::fmt::Debug>(value: &T) -> String {
    match serde_json::to_value(value) {
        Ok(serde_json::Value::String(name)) => name,
        Ok(other) => other.to_string(),
        Err(_) => format!("{value:?}"),
    }
}

#[cfg(test)]
#[path = "recording_header_tests.rs"]
mod tests;
