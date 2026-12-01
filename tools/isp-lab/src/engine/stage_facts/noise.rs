//! Модель шума кадра для стадий стенда: таблица устройства (`device-profiles/<устройство>/noise-profile.json`).
//!
//! # Правила
//! * Файл таблицы читается ОДИН раз при запуске движка ([`load_noise_table`]); разбирается на каждую серию
//!   ([`SeriesNoise::for_series`]): разбор сверяет устройство таблицы с устройством, записавшим серию
//!   (`series.json`, поле `environment.device`), — то же правило, что у ворот калибровки шума
//!   (`noise_calibration::table_export::device_identity`).
//! * Таблицы нет, она не разбирается или чужого устройства — это причина словами ([`SeriesNoise::problem`]): окно и
//!   текст снимка её показывают, а стадии получают «источник модели недоступен». Подмены профилем шума телефона
//!   (`SENSOR_NOISE_PROFILE`) нет: это был бы другой источник порогов без ведома владельца.
//! * На кадр модель берётся по камере и ISO из паспорта; ISO вне таблицы — исход источника как есть
//!   (`NoModelReason::IsoOutsideTable`), его называет стадия.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use camera_contract::frame_passport::RawFramePassport;
use noise_calibration::table_export::device_identity;
use noise_model::{DeviceNoiseTable, FrameNoiseFacts, NoiseModelOutcome, NoiseModelSource};
use raw_series::manifest::SeriesManifest;

/// Прочитанный файл таблицы шума (текст; разбор — на серию).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoiseTableFile {
    /// Откуда прочитан.
    pub path: PathBuf,
    /// Содержимое.
    pub text: String,
}

/// Таблица шума, как её узнал движок: прочитанный файл или причина, почему его нет.
pub type LoadedNoiseTable = Result<Arc<NoiseTableFile>, String>;

/// Читает файл таблицы шума. Ошибка — текст для окна (путь и причина).
pub fn load_noise_table(path: &Path) -> LoadedNoiseTable {
    std::fs::read_to_string(path)
        .map(|text| {
            Arc::new(NoiseTableFile {
                path: path.to_owned(),
                text,
            })
        })
        .map_err(|error| format!("таблица шума {} не прочитана: {error}", path.display()))
}

/// Модель шума кадра для стадий.
#[derive(Debug, Clone, PartialEq)]
pub enum FrameNoise {
    /// Источник спрошен; исход как есть.
    Resolved(NoiseModelOutcome),
    /// Источник спросить нельзя; слова причины.
    SourceUnavailable(String),
}

/// Источник модели шума открытой серии.
#[derive(Debug, Clone)]
pub struct SeriesNoise {
    source: Result<NoiseModelSource, String>,
}

impl SeriesNoise {
    /// Источник для серии: таблица разбирается под устройство, записавшее серию.
    pub fn for_series(table: &LoadedNoiseTable, manifest: &SeriesManifest) -> Self {
        Self {
            source: parse_for_series(table, manifest),
        }
    }

    /// Почему модели шума у серии нет (`None` — таблица загружена и годится серии).
    pub fn problem(&self) -> Option<&str> {
        self.source.as_ref().err().map(String::as_str)
    }

    /// Модель шума кадра по камере и ISO из паспорта.
    pub fn resolve(&self, passport: &RawFramePassport) -> FrameNoise {
        let source = match &self.source {
            Ok(source) => source,
            Err(problem) => return FrameNoise::SourceUnavailable(problem.clone()),
        };
        let iso = passport
            .capture
            .details()
            .and_then(|details| details.result.sensitivity_iso);
        let Some(iso) = iso else {
            return FrameNoise::SourceUnavailable("у кадра нет ISO в результате камеры".to_owned());
        };
        FrameNoise::Resolved(source.resolve(&FrameNoiseFacts {
            camera: &passport.stream.camera,
            iso,
            // Таблица устройства профиль телефона не читает; подавать его — значит обещать то, чего нет.
            phone_profile: None,
        }))
    }
}

/// Разбор таблицы под устройство серии.
fn parse_for_series(table: &LoadedNoiseTable, manifest: &SeriesManifest) -> Result<NoiseModelSource, String> {
    let file = table.as_ref().map_err(Clone::clone)?;
    let device = device_identity(&manifest.environment.device)
        .map_err(|error| format!("таблица шума {}: {error}", file.path.display()))?;
    let parsed = DeviceNoiseTable::parse(&file.text, &device)
        .map_err(|error| format!("таблица шума {}: {error}", file.path.display()))?;
    Ok(NoiseModelSource::DeviceTable(Arc::new(parsed)))
}

#[cfg(test)]
#[path = "noise_tests.rs"]
mod tests;
