//! Секция конфига `raw_series` и проверка согласованности сборки REC.
//!
//! Модуль компилируется ВСЕГДА (и без фичи `raw-series`): сборка без рекордера обязана громко отказать на
//! конфиге REC названием поля, а не сообщением serde «неизвестное поле». Поэтому без фичи секция разбирается
//! как «что угодно» (`IgnoredAny`), а смысл ей придаёт только сборка с фичей.
//!
//! Согласованность (REC ⇔ секция ⇔ чтение буфера процессором) проверяет [`check_consistency`]:
//! * `build_type = "rec"` требует фичу `raw-series`, секцию `raw_series` и `camera.android.raw_reader_cpu_access =
//!   "gpu_and_cpu_read"` (без CPU-usage буфера рекордеру нечего читать);
//! * секция `raw_series` и CPU-чтение вне REC — отказ (иначе обычная сборка молча платила бы за чтение буфера).
//!
//! Фича без REC допустима: так собираются тесты `--all-features`; рекордер при этом не поднимается, пока нет секции.

use camera_android::RawReaderCpuAccess;

use crate::runtime_config::BuildType;

#[cfg(feature = "raw-series")]
mod section {
    use std::path::PathBuf;

    use raw_series_recorder::RecorderConfig;
    use serde::Deserialize;

    /// Как часто обновляется плашка статуса и как долго держится причина отказа.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
    #[serde(deny_unknown_fields, default)]
    pub struct PlateConfig {
        /// Период обновления плашки, мс: 200 мс = 5 Гц, чтобы не заваливать платформу командами показа.
        pub refresh_interval_ms: u32,
        /// Сколько держать на плашке причину отказа начать серию, мс, прежде чем вернуть обычный статус.
        pub refusal_hold_ms: u32,
        /// Сколько показывать плашку в простое (итог серии или «REC готов» после запуска), мс, прежде чем
        /// убрать её с экрана. Во время записи плашка видна всегда. Плашка внизу перекрывает кнопки экрана,
        /// поэтому в простое она не висит постоянно (замечание владельца на приёмке 29.11.2026).
        pub idle_display_ms: u32,
    }

    impl Default for PlateConfig {
        fn default() -> Self {
            Self {
                refresh_interval_ms: 200,
                refusal_hold_ms: 4_000,
                // 5 с — успеть прочитать итог серии (кадры, пропуски, место) и не мешать следующему действию.
                idle_display_ms: 5_000,
            }
        }
    }

    /// Сроки и допуски сценария adb `raw-series` (плана они не касаются: это свойства стенда, а не прогона).
    #[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
    #[serde(deny_unknown_fields, default)]
    pub struct ScenarioTuning {
        /// Сколько ждать применения ручной экспозиции по результатам кадров, мс.
        pub apply_timeout_ms: u64,
        /// Допуск отличия применённых ISO и выдержки от заказанных (доля): HAL округляет значения.
        pub apply_tolerance_fraction: f64,
        /// Предел ожидания конца серии, мс: страховка от зависшей серии (рекордер сам кончает серию без кадров).
        pub max_series_wait_ms: u64,
    }

    impl Default for ScenarioTuning {
        fn default() -> Self {
            Self {
                apply_timeout_ms: 3_000,
                apply_tolerance_fraction: 0.05,
                max_series_wait_ms: 120_000,
            }
        }
    }

    /// Секция `raw_series` конфига нативной части (её присылает Kotlin только в сборке REC).
    #[derive(Debug, Clone, PartialEq, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct RawSeriesRuntimeConfig {
        /// Абсолютный каталог внешних файлов приложения; серии лежат в его подкаталоге `raw-series`.
        pub directory: PathBuf,
        /// Параметры рекордера (все со значениями по умолчанию).
        #[serde(default)]
        pub recorder: RecorderConfig,
        /// Плашка статуса записи.
        #[serde(default)]
        pub plate: PlateConfig,
        /// Сценарий adb `raw-series`.
        #[serde(default)]
        pub scenario: ScenarioTuning,
    }

    /// Имя подкаталога серий внутри `directory`.
    pub const SERIES_SUBDIRECTORY: &str = "raw-series";

    impl RawSeriesRuntimeConfig {
        /// Каталог, в котором рекордер создаёт каталоги серий.
        pub fn series_root(&self) -> PathBuf {
            self.directory.join(SERIES_SUBDIRECTORY)
        }
    }
}

#[cfg(feature = "raw-series")]
pub use section::{PlateConfig, RawSeriesRuntimeConfig, SERIES_SUBDIRECTORY, ScenarioTuning};

/// Тип секции в разборе конфига: настоящая секция с фичей, «что угодно» без неё.
#[cfg(feature = "raw-series")]
pub type RawSeriesSection = RawSeriesRuntimeConfig;
/// Без фичи секция не имеет смысла: разбираем и отвергаем проверкой согласованности (с названием поля).
#[cfg(not(feature = "raw-series"))]
pub type RawSeriesSection = serde::de::IgnoredAny;

/// Что не сходится в конфиге REC. Текст называет поле.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RawSeriesConfigError {
    #[error("build_type = \"rec\", но библиотека собрана без cargo-фичи raw-series: писать серии нечем")]
    RecBuildWithoutFeature,
    #[error("build_type = \"rec\": нет секции raw_series (каталог серий)")]
    RecWithoutSection,
    #[error(
        "build_type = \"rec\": camera.android.raw_reader_cpu_access должен быть \"gpu_and_cpu_read\" (рекордер читает буфер процессором)"
    )]
    RecWithoutCpuRead,
    #[error("секция raw_series допустима только при build_type = \"rec\"")]
    SectionOutsideRec,
    #[error("camera.android.raw_reader_cpu_access = \"gpu_and_cpu_read\" допустим только при build_type = \"rec\"")]
    CpuReadOutsideRec,
    #[error("raw_series.directory должен быть абсолютным путём, а не {path:?}")]
    DirectoryNotAbsolute { path: String },
    #[error(
        "raw_series.recorder.first_frame_timeout_ms ({first_frame_timeout_ms}) должен быть меньше camera_screen.screen.capture.capture_timeout_ms ({capture_timeout_ms})"
    )]
    FirstFrameTimeoutNotBelowScreen {
        first_frame_timeout_ms: u32,
        capture_timeout_ms: u32,
    },
    #[error("raw_series.recorder: {0}")]
    Recorder(String),
}

/// Что известно о секции `raw_series` на момент проверки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionPresence {
    Absent,
    Present,
}

/// Проверяет согласованность типа сборки, фичи, секции и режима чтения буфера. Первая найденная проблема — отказ.
pub fn check_consistency(
    build_type: BuildType,
    section: SectionPresence,
    cpu_access: RawReaderCpuAccess,
) -> Result<(), RawSeriesConfigError> {
    let wants_cpu_read = cpu_access == RawReaderCpuAccess::GpuAndCpuRead;
    if build_type == BuildType::Rec {
        if !cfg!(feature = "raw-series") {
            return Err(RawSeriesConfigError::RecBuildWithoutFeature);
        }
        if section == SectionPresence::Absent {
            return Err(RawSeriesConfigError::RecWithoutSection);
        }
        if !wants_cpu_read {
            return Err(RawSeriesConfigError::RecWithoutCpuRead);
        }
        return Ok(());
    }
    if section == SectionPresence::Present {
        return Err(RawSeriesConfigError::SectionOutsideRec);
    }
    if wants_cpu_read {
        return Err(RawSeriesConfigError::CpuReadOutsideRec);
    }
    Ok(())
}

#[cfg(feature = "raw-series")]
impl RawSeriesRuntimeConfig {
    /// Проверяет значения самой секции (путь, параметры рекордера).
    pub fn validate(&self) -> Result<(), RawSeriesConfigError> {
        if !self.directory.is_absolute() {
            return Err(RawSeriesConfigError::DirectoryNotAbsolute {
                path: self.directory.display().to_string(),
            });
        }
        self.recorder
            .validate()
            .map_err(|error| RawSeriesConfigError::Recorder(error.to_string()))
    }

    /// Согласует рекордер с экраном: экран ждёт `CaptureSecured` не дольше `capture_timeout_ms`, а оно приходит
    /// после первого кадра (`first_frame_timeout_ms`). Иначе экран объявил бы серию потерянной раньше отказа камеры.
    pub fn validate_against_screen(&self, capture_timeout_ms: u32) -> Result<(), RawSeriesConfigError> {
        if self.recorder.first_frame_timeout_ms >= capture_timeout_ms {
            return Err(RawSeriesConfigError::FirstFrameTimeoutNotBelowScreen {
                first_frame_timeout_ms: self.recorder.first_frame_timeout_ms,
                capture_timeout_ms,
            });
        }
        Ok(())
    }
}

/// В сборке REC страница настроек показывает строку «Длина серии» (решение владельца сессии 01): флаг ставит
/// Rust по типу сборки, а не Kotlin.
#[cfg(feature = "raw-series")]
pub fn show_recorder_rows(screen: &mut camera_screen::ScreenConfig) {
    screen.settings_page.recorder_rows = camera_screen::RecorderRows::Shown;
}

#[cfg(test)]
mod tests {
    use super::*;

    const GPU_ONLY: RawReaderCpuAccess = RawReaderCpuAccess::GpuOnly;
    const CPU_READ: RawReaderCpuAccess = RawReaderCpuAccess::GpuAndCpuRead;

    #[test]
    fn ordinary_builds_without_section_and_cpu_read_are_consistent() {
        for build in [BuildType::Debug, BuildType::Release] {
            assert_eq!(check_consistency(build, SectionPresence::Absent, GPU_ONLY), Ok(()));
        }
    }

    #[test]
    fn section_or_cpu_read_outside_rec_is_refused_by_name() {
        assert_eq!(
            check_consistency(BuildType::Release, SectionPresence::Present, GPU_ONLY),
            Err(RawSeriesConfigError::SectionOutsideRec)
        );
        assert_eq!(
            check_consistency(BuildType::Debug, SectionPresence::Absent, CPU_READ),
            Err(RawSeriesConfigError::CpuReadOutsideRec)
        );
    }

    #[cfg(feature = "raw-series")]
    #[test]
    fn rec_needs_section_and_cpu_read() {
        assert_eq!(
            check_consistency(BuildType::Rec, SectionPresence::Present, CPU_READ),
            Ok(())
        );
        assert_eq!(
            check_consistency(BuildType::Rec, SectionPresence::Absent, CPU_READ),
            Err(RawSeriesConfigError::RecWithoutSection)
        );
        let error = check_consistency(BuildType::Rec, SectionPresence::Present, GPU_ONLY).expect_err("нет CPU-чтения");
        assert_eq!(error, RawSeriesConfigError::RecWithoutCpuRead);
        assert!(error.to_string().contains("raw_reader_cpu_access"), "{error}");
    }

    #[cfg(not(feature = "raw-series"))]
    #[test]
    fn rec_build_type_without_the_feature_is_refused() {
        assert_eq!(
            check_consistency(BuildType::Rec, SectionPresence::Present, CPU_READ),
            Err(RawSeriesConfigError::RecBuildWithoutFeature)
        );
    }

    #[cfg(feature = "raw-series")]
    #[test]
    fn relative_directory_is_refused_with_the_field_name() {
        let config: RawSeriesRuntimeConfig = serde_json::from_str(r#"{"directory":"relative/dir"}"#).expect("разбор");
        let error = config.validate().expect_err("путь не абсолютный");
        assert!(error.to_string().contains("raw_series.directory"), "{error}");
        let ok: RawSeriesRuntimeConfig = serde_json::from_str(r#"{"directory":"/data/x"}"#).expect("разбор");
        assert_eq!(ok.validate(), Ok(()));
        assert_eq!(ok.series_root(), std::path::PathBuf::from("/data/x/raw-series"));
    }

    #[cfg(feature = "raw-series")]
    #[test]
    fn unknown_key_in_section_is_an_error() {
        assert!(serde_json::from_str::<RawSeriesRuntimeConfig>(r#"{"directory":"/x","dir":"/y"}"#).is_err());
        assert!(serde_json::from_str::<RawSeriesRuntimeConfig>(r#"{"directory":"/x","plate":{"hz":5}}"#).is_err());
    }
}
