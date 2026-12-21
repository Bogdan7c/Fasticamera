//! Настройки источника на один прогон (решение владельца `sim-08`: «из сцены, на время»).
//!
//! Материал снят с настройками телефона, и показывать его надо с ними: стабилизация, шумодав, вид, белое. Настройки
//! самого ПК при этом не переписываются:
//! * настройки и память белого источника кладутся в СВОИ файлы папки приложения ([`SOURCE_SETTINGS_FILE`],
//!   [`SOURCE_WHITE_FILE`]), а конфиг запуска указывает приложению на них ([`ConfigOverrides`]);
//! * вид картинки уходит в сборку полем запуска ([`LaunchLook::ThisRunOnly`]): пресеты владельца остаются общими;
//! * чем настройки материала отличаются от настроек ПК — пометками на доске источника.
//!
//! Две вещи из материала намеренно не берутся: группа «Debug» (это инструменты прогона — «чёрный ящик», сетки, —
//! а не картинка) и «пресет при запуске» (вид задаёт сам материал).

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use app_config::{
    CURRENT_SCHEMA_VERSION, SettingsDrift, SettingsJsonError, SettingsUnfolding, StoreMode, diff_settings,
    unfold_settings_snapshot,
};
use camera_contract::control::{ColorTemperature, Tint, WhiteBalanceSetting};
use camera_core::white::{
    RememberedOrigin, WhiteFollowRecord, WhiteFollowSpeed, WhiteKeeping, WhiteMemoryRecord, WhiteResumeRule,
};
use camera_source::{Notice, NoticeKey, NoticeKind, SourceDevice, SourceSettings};
use fasticamera::app_assembly::LaunchLook;
use fasticamera::runtime_config::RuntimeConfig;
use fasticamera::white_memory::{
    WhiteMemoryConfig, WhiteMemoryFile, WhiteMemoryMode, WhiteMemoryUpdate, WhiteRecordSink,
};
use look_contract::LookRecipe;
use serde::Deserialize;
use serde_json::{Value, json};
use settings_contract::{AppSettings, StartupPreset, VideoQuickDefaults};

use super::config::ConfigOverrides;

/// Файл настроек источника в папке приложения.
pub const SOURCE_SETTINGS_FILE: &str = "settings-source.json";
/// Файл памяти белого источника в папке приложения.
pub const SOURCE_WHITE_FILE: &str = "white-source.json";

/// Ветви настроек, которые из материала не действуют: называть их «действующими из сцены» было бы неправдой.
/// Умолчания видео подменяются живыми значениями, фонарик при запуске всегда выключен, остальное — см. модуль.
const NOT_TAKEN_PATHS: [&str; 4] = ["video_defaults", "video.torch", "look.startup", "debug"];

/// Что настройки источника меняют в запуске.
#[derive(Debug, Default)]
pub struct SourceProfile {
    /// Что переписать в конфиге запуска.
    pub overrides: ConfigOverrides,
    /// Вид первого кадра.
    pub look: LaunchLook,
    /// Расхождения и то, что прочитать не вышло.
    pub notices: Vec<Notice>,
}

/// Файлы настроек источника не записались: запускаться с настройками ПК под видом сцены нельзя.
#[derive(Debug, thiserror::Error)]
pub enum SourceSettingsError {
    #[error("файл настроек источника {path}: {reason}")]
    File { path: PathBuf, reason: String },
    #[error("настройки источника не сериализуются: {0}")]
    Serialize(#[from] serde_json::Error),
    #[error("настройки материала не сравниваются с настройками ПК: {0}")]
    Compare(#[from] SettingsJsonError),
}

/// Готовит настройки источника: пишет его файлы в `app_dir` и называет, что переопределить. `pc` — конфиг запуска
/// ПК без переопределений: по нему читаются настройки ПК для сравнения.
pub fn prepare_source_profile(
    pc: &RuntimeConfig,
    app_dir: &Path,
    device: Option<SourceDevice>,
    settings: Option<&SourceSettings>,
) -> Result<SourceProfile, SourceSettingsError> {
    let mut profile = SourceProfile {
        overrides: ConfigOverrides {
            device,
            ..ConfigOverrides::default()
        },
        ..SourceProfile::default()
    };
    // Живая камера настроек не приносит: действуют настройки ПК.
    let Some(settings) = settings else {
        return Ok(profile);
    };
    if let Some(text) = &settings.app_settings {
        apply_app_settings(&mut profile, pc, app_dir, text)?;
    }
    write_white(&mut profile, pc, app_dir, settings.white.as_deref())?;
    if let Some(text) = &settings.look {
        apply_look(&mut profile, text);
    }
    Ok(profile)
}

/// Настройки приложения из материала: пометки о различиях и свой файл настроек.
fn apply_app_settings(
    profile: &mut SourceProfile,
    pc: &RuntimeConfig,
    app_dir: &Path,
    text: &str,
) -> Result<(), SourceSettingsError> {
    let SettingsUnfolding {
        mut settings, drift, ..
    } = match unfold_settings_snapshot(text) {
        Ok(unfolding) => unfolding,
        Err(error) => {
            profile.notices.push(notice(
                "settings_source",
                NoticeKind::Unavailable,
                format!("настройки источника не читаются ({error}): действуют настройки ПК"),
            ));
            return Ok(());
        }
    };
    profile.notices.extend(drift.iter().map(drift_notice));
    match pc_settings(pc, app_dir) {
        Ok(pc_values) => {
            // Группа «Debug» остаётся настройкой ПК: по ней же сравнение её и не называет.
            settings.debug = pc_values.debug;
            profile.notices.extend(difference_notices(&pc_values, &settings)?);
        }
        Err(reason) => {
            // Настройки ПК неизвестны, а отладочные инструменты материала на ПК не переносятся: по умолчанию.
            settings.debug = AppSettings::default().debug;
            profile.notices.push(notice(
                "settings_pc",
                NoticeKind::Unavailable,
                format!("настройки ПК не читаются ({reason}): сравнить настройки не с чем"),
            ));
        }
    }
    // Запуск возвращает «не сохраняемые» видео-ручки к умолчаниям: умолчания равны живым значениям материала, и
    // сброс их не меняет.
    settings.video_defaults = VideoQuickDefaults::taken_from(&settings.video);
    // Пресеты телефона по номерам на ПК не найдутся; вид и так задаёт материал.
    settings.look.startup = StartupPreset::LastUsed;
    write_settings_file(&app_dir.join(SOURCE_SETTINGS_FILE), &settings)?;
    profile.overrides.settings_file = Some(SOURCE_SETTINGS_FILE);
    Ok(())
}

/// Настройки, с которыми ПК запустился бы без материала.
fn pc_settings(pc: &RuntimeConfig, app_dir: &Path) -> Result<AppSettings, String> {
    let store = pc.app_config();
    let mut settings = AppSettings::default();
    if store.mode == StoreMode::File {
        match std::fs::read_to_string(app_dir.join(&store.file_name)) {
            Ok(text) => {
                settings = unfold_settings_snapshot(&text)
                    .map_err(|error| error.to_string())?
                    .settings;
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    settings.prepare_video_for_launch();
    Ok(settings)
}

/// По пометке на каждый лист настроек, где материал и ПК расходятся.
fn difference_notices(pc: &AppSettings, source: &AppSettings) -> Result<Vec<Notice>, SourceSettingsError> {
    let changes = diff_settings(pc, source)?;
    let pc_tree = serde_json::to_value(pc)?;
    Ok(changes
        .into_iter()
        .filter(|change| !not_taken(&change.path))
        .map(|change| {
            let pc_value = change
                .path
                .split('.')
                .try_fold(&pc_tree, |node, key| node.get(key))
                .unwrap_or(&Value::Null);
            notice(
                &format!("settings.{}", change.path),
                NoticeKind::Mismatch,
                format!(
                    "{}: у источника {}, на ПК {} (действует источник)",
                    change.path,
                    plain_value(&change.value),
                    plain_value(pc_value)
                ),
            )
        })
        .collect())
}

/// Значение настройки для человека: без кавычек и скобок JSON, дробное — не длиннее двух знаков.
fn plain_value(value: &Value) -> String {
    match value {
        Value::Null => "нет".to_owned(),
        Value::Bool(true) => "вкл".to_owned(),
        Value::Bool(false) => "выкл".to_owned(),
        Value::Number(number) => match number.as_f64() {
            Some(fraction) if number.is_f64() => rounded(fraction),
            _ => number.to_string(),
        },
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(plain_value).collect::<Vec<_>>().join(", "),
        Value::Object(fields) => fields
            .iter()
            .map(|(name, field)| format!("{name} {}", plain_value(field)))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// `0.3333` → `0.33`, `2.50` → `2.5`, `4.0` → `4`.
fn rounded(fraction: f64) -> String {
    let text = format!("{fraction:.2}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    // Крошечное отрицательное округляется в «минус ноль».
    if trimmed == "-0" { "0" } else { trimmed }.to_owned()
}

/// Ветвь настроек из материала не действует.
fn not_taken(path: &str) -> bool {
    NOT_TAKEN_PATHS.iter().any(|branch| {
        path.strip_prefix(branch)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
    })
}

/// Пометка о настройке, которую сборка ПК понимает не так, как сборка, снимавшая материал.
fn drift_notice(drift: &SettingsDrift) -> Notice {
    let (path, text) = match drift {
        SettingsDrift::UnknownSkipped { path } => (
            path.as_str(),
            format!("{path}: эта сборка такой настройки не знает, пропущена"),
        ),
        SettingsDrift::MissingDefaulted { path } => (
            path.as_str(),
            format!("{path}: у источника не задана, действует значение по умолчанию"),
        ),
        SettingsDrift::ValueRejected { path, reason } => (
            path.as_str(),
            format!("{path}: значение у источника не подходит ({reason}), действует значение по умолчанию"),
        ),
        SettingsDrift::NewerSchema { found, supported } => (
            "schema",
            format!("настройки источника новее этой сборки (схема {found}, известна {supported})"),
        ),
    };
    notice(&format!("settings_drift.{path}"), NoticeKind::Mismatch, text)
}

/// Свой файл настроек в формате `settings.json`. Метка переноса белого стоит: прежний `white.json` ПК в него не нужен.
fn write_settings_file(path: &Path, settings: &AppSettings) -> Result<(), SourceSettingsError> {
    let document = json!({
        "schema_version": CURRENT_SCHEMA_VERSION,
        "settings": serde_json::to_value(settings)?,
        "imported": { "legacy_white": true },
    });
    std::fs::write(path, serde_json::to_vec_pretty(&document)?).map_err(|error| SourceSettingsError::File {
        path: path.to_owned(),
        reason: error.to_string(),
    })
}

/// Белое материала в свой файл памяти: писатель тот же, что у приложения. Белого нет — память источника пуста, и
/// белую ПК материал не наследует.
fn write_white(
    profile: &mut SourceProfile,
    pc: &RuntimeConfig,
    app_dir: &Path,
    text: Option<&str>,
) -> Result<(), SourceSettingsError> {
    let path = app_dir.join(SOURCE_WHITE_FILE);
    // Файл прошлого прогона к этому материалу не относится.
    match std::fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(SourceSettingsError::File {
                path,
                reason: error.to_string(),
            });
        }
    }
    profile.overrides.white_file = Some(SOURCE_WHITE_FILE);
    let Some(text) = text else {
        return Ok(());
    };
    let update = match white_update(text) {
        Ok(update) => update,
        Err(reason) => {
            profile.notices.push(notice(
                "white_source",
                NoticeKind::Unavailable,
                format!("белое у источника не читается ({reason}): белое берётся как при первом запуске"),
            ));
            return Ok(());
        }
    };
    let config = WhiteMemoryConfig {
        mode: WhiteMemoryMode::File,
        file_name: SOURCE_WHITE_FILE.to_owned(),
        ..pc.camera().white_memory.clone()
    };
    WhiteMemoryFile::open(app_dir, &config)
        .file
        .write(&update)
        .map_err(|error| SourceSettingsError::File {
            path,
            reason: error.to_string(),
        })?;
    Ok(())
}

/// Белое в записи сцены (`SceneWhite` приложения): нужные поля.
#[derive(Deserialize)]
struct SceneWhiteText {
    held: HeldWhiteText,
    follow_state: KindText,
    follow_speed: WhiteFollowSpeed,
    resume_rule: WhiteResumeRule,
}

#[derive(Deserialize)]
struct HeldWhiteText {
    setting: WhiteSettingText,
    origin: KindText,
}

#[derive(Deserialize)]
struct WhiteSettingText {
    temperature: f64,
    tint: f64,
}

/// Вариант перечисления, записанный полем `kind`.
#[derive(Deserialize)]
struct KindText {
    kind: String,
}

/// Что записать в память белого по белому сцены.
fn white_update(text: &str) -> Result<WhiteMemoryUpdate, String> {
    let white: SceneWhiteText = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let origin = match white.held.origin.kind.as_str() {
        "source" => Some(RememberedOrigin::Source),
        "manual" => Some(RememberedOrigin::Manual),
        // Запасной свет — белую ещё никто не называл: помнить нечего.
        "fallback" => None,
        other => return Err(format!("неизвестное происхождение белого {other}")),
    };
    let record = match origin {
        Some(origin) => {
            let setting = WhiteBalanceSetting {
                temperature: ColorTemperature::from_kelvin(white.held.setting.temperature)
                    .map_err(|error| error.to_string())?,
                tint: Tint::from_duv(white.held.setting.tint).map_err(|error| error.to_string())?,
            };
            Some(WhiteMemoryRecord { setting, origin })
        }
        None => None,
    };
    let keeping = match white.follow_state.kind.as_str() {
        "off" => WhiteKeeping::Hold,
        "following" | "held_by_lock" | "paused" => WhiteKeeping::FollowSource,
        other => return Err(format!("неизвестное состояние слежения белого {other}")),
    };
    Ok(WhiteMemoryUpdate {
        record,
        rule: Some(white.resume_rule),
        follow: Some(WhiteFollowRecord {
            keeping,
            speed: Some(white.follow_speed),
        }),
    })
}

/// Снимок вида сцены: действующий рецепт (файл пресетов телефона из него не нужен).
#[derive(Deserialize)]
struct SceneLookText {
    active_recipe: LookRecipe,
}

fn apply_look(profile: &mut SourceProfile, text: &str) {
    match serde_json::from_str::<SceneLookText>(text) {
        Ok(look) => profile.look = LaunchLook::ThisRunOnly(look.active_recipe),
        Err(error) => profile.notices.push(notice(
            "look_source",
            NoticeKind::Unavailable,
            format!("вид у источника не читается ({error}): действует вид ПК"),
        )),
    }
}

fn notice(key: &str, kind: NoticeKind, text: String) -> Notice {
    Notice {
        key: NoticeKey::new(key),
        kind,
        text,
    }
}

#[cfg(test)]
#[path = "source_settings_tests.rs"]
mod tests;
