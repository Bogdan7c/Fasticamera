//! Секция `raw_scene` конфига запуска: всё, что служба сцены берёт числами и путями (ничего не зашито в коде).
//!
//! `deny_unknown_fields`: опечатка в ключе — ошибка запуска с названием поля, а не молча забытая настройка.
//! Умолчания подобраны под OnePlus 11 (RAW10 4096×3072, 60 к/с) и сверены с рекордером сцены (E96).

use std::path::PathBuf;
use std::time::Duration;

use raw_series_recorder::{SceneRecorderConfig, SceneRecorderConfigError};
use serde::Deserialize;
use thiserror::Error;

/// Секция `raw_scene` конфига запуска.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RawSceneSection {
    /// Каталог сцен (`<externalFilesDir>/raw-scenes`, его присылает Kotlin). `None` — каталога нет: сцену снять
    /// нечем, кнопка записи не взводится на сцену.
    pub directory: Option<PathBuf>,
    /// Параметры рекордера сцены: очередь, пределы объёма, разгон, таймауты.
    pub recorder: SceneRecorderConfig,
    /// На сколько кадров впереди последнего опубликованного камерой кадра выбирается граница сцены `S` (E98).
    /// Должна покрывать ответ рендера на границу; кадры ≥ `S`, пришедшие раньше подтверждения, рекордер
    /// придерживает, но не больше `recorder.gate_hold_limit_frames`.
    pub boundary_margin_frames: u32,
    /// Сколько раз можно сдвинуть границу дальше (рендер опоздал, придержанных кадров стало слишком много),
    /// прежде чем отказать в старте. С каждой попыткой запас растёт: n-я попытка берёт `n × запас`.
    pub boundary_attempts: u32,
    /// Сколько ждать ответа рендера на команду границы, мс.
    pub boundary_answer_timeout_ms: u32,
    /// Шаг опроса статуса рендера при ожидании ответа, мс.
    pub render_poll_ms: u32,
    /// Как часто пересчитывать готовность «кнопка снимет сцену» (она читает свободное место накопителя), мс.
    pub readiness_refresh_ms: u32,
    /// Сколько ждать, пока поток камеры вернётся собранным под тумблер «RAW Scene» после перезапуска (взвод записи
    /// видео), мс. Перезапуск сессии камеры — сотни миллисекунд; срок с запасом на медленный запуск.
    pub stream_rebuild_timeout_ms: u32,
    /// Шаг опроса потока при ожидании его пересборки, мс.
    pub stream_rebuild_poll_ms: u32,
    /// Частота сырого звука сцены, Гц (платформа может открыть другую: в сцену идёт то, что открылось на деле).
    pub audio_sample_rate_hz: u32,
    /// Число каналов сырого звука сцены.
    pub audio_channel_count: u8,
    /// Просить ли 24 бита (если система не даст, откроется 16).
    pub audio_prefer_24bit: bool,
}

impl Default for RawSceneSection {
    fn default() -> Self {
        Self {
            directory: None,
            recorder: SceneRecorderConfig::default(),
            // 30 кадров = полсекунды на 60 к/с: с запасом на ответ рендера и запись манифеста.
            boundary_margin_frames: 30,
            boundary_attempts: 4,
            boundary_answer_timeout_ms: 2_000,
            render_poll_ms: 2,
            // Свободное место меняется медленно; чаще читать накопитель незачем.
            readiness_refresh_ms: 5_000,
            stream_rebuild_timeout_ms: 4_000,
            stream_rebuild_poll_ms: 20,
            // Как у видео: 48 кГц, два канала, 24 бита с откатом на 16.
            audio_sample_rate_hz: 48_000,
            audio_channel_count: 2,
            audio_prefer_24bit: true,
        }
    }
}

/// Секция не годится.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum RawSceneConfigError {
    #[error("raw_scene.{field} = 0: значение должно быть больше нуля")]
    ZeroValue { field: &'static str },
    #[error("raw_scene.recorder: {0}")]
    Recorder(#[from] SceneRecorderConfigError),
}

impl RawSceneSection {
    /// Проверяет значения, без которых служба не работает.
    pub fn validate(&self) -> Result<(), RawSceneConfigError> {
        let must_be_positive = [
            ("boundary_margin_frames", self.boundary_margin_frames),
            ("boundary_attempts", self.boundary_attempts),
            ("boundary_answer_timeout_ms", self.boundary_answer_timeout_ms),
            ("render_poll_ms", self.render_poll_ms),
            ("readiness_refresh_ms", self.readiness_refresh_ms),
            ("stream_rebuild_timeout_ms", self.stream_rebuild_timeout_ms),
            ("stream_rebuild_poll_ms", self.stream_rebuild_poll_ms),
            ("audio_sample_rate_hz", self.audio_sample_rate_hz),
            ("audio_channel_count", u32::from(self.audio_channel_count)),
        ];
        for (field, value) in must_be_positive {
            if value == 0 {
                return Err(RawSceneConfigError::ZeroValue { field });
            }
        }
        self.recorder.validate()?;
        Ok(())
    }

    pub(crate) fn boundary_answer_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.boundary_answer_timeout_ms))
    }

    /// Длина разгона сцены (она в конфиге рекордера; экрану она нужна целиком, пока кадров ещё нет).
    pub(crate) fn warm_up(&self) -> Duration {
        Duration::from_millis(u64::from(self.recorder.warm_up_ms))
    }

    pub(crate) fn render_poll_step(&self) -> Duration {
        Duration::from_millis(u64::from(self.render_poll_ms))
    }

    pub fn stream_rebuild_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.stream_rebuild_timeout_ms))
    }

    pub fn stream_rebuild_poll(&self) -> Duration {
        Duration::from_millis(u64::from(self.stream_rebuild_poll_ms))
    }

    pub(crate) fn readiness_refresh(&self) -> Duration {
        Duration::from_millis(u64::from(self.readiness_refresh_ms))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_section_gives_documented_defaults_and_is_valid() {
        let section: RawSceneSection = serde_json::from_str("{}").expect("пустая секция — умолчания");
        assert_eq!(section, RawSceneSection::default());
        assert_eq!(section.boundary_margin_frames, 30);
        assert_eq!(section.directory, None);
        section.validate().expect("умолчания допустимы");
    }

    #[test]
    fn named_fields_override_defaults_and_nested_recorder_is_read() {
        let section: RawSceneSection = serde_json::from_str(
            r#"{"directory": "/scenes", "boundary_attempts": 9, "recorder": {"warm_up_ms": 500}}"#,
        )
        .expect("частичная секция");
        assert_eq!(section.directory, Some(PathBuf::from("/scenes")));
        assert_eq!(section.boundary_attempts, 9);
        assert_eq!(section.recorder.warm_up_ms, 500);
        assert_eq!(section.boundary_margin_frames, 30, "остальное — умолчания");
    }

    #[test]
    fn unknown_keys_are_errors_at_both_levels() {
        assert!(serde_json::from_str::<RawSceneSection>(r#"{"directroy": "/x"}"#).is_err());
        assert!(serde_json::from_str::<RawSceneSection>(r#"{"recorder": {"warm_up": 1}}"#).is_err());
    }

    #[test]
    fn validation_names_the_zero_field_and_the_recorder_problem() {
        let broken = RawSceneSection {
            boundary_attempts: 0,
            ..RawSceneSection::default()
        };
        assert_eq!(
            broken.validate(),
            Err(RawSceneConfigError::ZeroValue {
                field: "boundary_attempts"
            })
        );
        let mut recorder_broken = RawSceneSection::default();
        recorder_broken.recorder.wait_tick_ms = 0;
        assert!(matches!(
            recorder_broken.validate(),
            Err(RawSceneConfigError::Recorder(_))
        ));
    }
}
