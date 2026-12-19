//! Секция `raw_scene` конфига запуска: всё, что служба сцены берёт числами и путями (ничего не зашито в коде).
//!
//! `deny_unknown_fields`: опечатка в ключе — ошибка запуска с названием поля, а не молча забытая настройка.
//! Умолчания подобраны под OnePlus 11 (RAW10 4096×3072, 60 к/с) и сверены с рекордером сцены (E96).

use std::path::PathBuf;
use std::time::Duration;

use camera_contract::stream::TargetFrameRate;
use raw_series_recorder::{SceneRecorderConfig, SceneRecorderConfigError};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer};
use thiserror::Error;

use super::warm_up::{WarmUpError, WarmUpRule};

/// Правило разгона по умолчанию: минимум, мс (решение владельца 18.12, FR94).
const DEFAULT_WARM_UP_MIN_MS: u32 = 1_000;
/// Запас сверх памяти шумодава по умолчанию, кадры: стабилизатору нужны 4 кадра «взгляда вперёд».
const DEFAULT_WARM_UP_DENOISE_MARGIN_FRAMES: u32 = 4;

/// Группа `raw_scene.warm_up`: правило, по которому служба сцены вычисляет длину разгона на старте каждой сцены.
/// Саму длину задать нельзя: она зависит от частоты кадров и памяти шумодава (см. `warm_up`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct WarmUpSection {
    /// Минимальная длина разгона, мс. Ноль — ошибка запуска.
    pub min_ms: u32,
    /// Запас сверх самой длинной памяти шумодава, кадры (0 допустим).
    pub denoise_margin_frames: u32,
}

impl Default for WarmUpSection {
    fn default() -> Self {
        Self {
            min_ms: DEFAULT_WARM_UP_MIN_MS,
            denoise_margin_frames: DEFAULT_WARM_UP_DENOISE_MARGIN_FRAMES,
        }
    }
}

impl WarmUpSection {
    /// Проверенное правило разгона для чистого модуля `warm_up`.
    pub fn rule(&self) -> Result<WarmUpRule, WarmUpError> {
        WarmUpRule::new(self.min_ms, self.denoise_margin_frames)
    }
}

/// Текст отказа на ключ `raw_scene.recorder.warm_up_ms`: длину разгона больше не задают числом.
const RECORDER_WARM_UP_KEY_REFUSAL: &str = "raw_scene.recorder.warm_up_ms задавать нельзя: длина разгона вычисляется на \
    старте сцены (память шумодава и частота кадров); правило настраивается группой raw_scene.warm_up \
    (min_ms, denoise_margin_frames)";

/// Читает `raw_scene.recorder`, отвергая ключ `warm_up_ms` понятной ошибкой с названием новой группы.
///
/// Конфиг запуска — JSON, поэтому секцию можно прочитать как `serde_json::Value`, проверить ключ и только потом
/// разобрать строго (`deny_unknown_fields` самого рекордера остаётся в силе для остальных ключей).
fn recorder_without_warm_up_key<'de, D>(deserializer: D) -> Result<SceneRecorderConfig, D::Error>
where
    D: Deserializer<'de>,
{
    let section = serde_json::Value::deserialize(deserializer)?;
    if section.get("warm_up_ms").is_some() {
        return Err(D::Error::custom(RECORDER_WARM_UP_KEY_REFUSAL));
    }
    SceneRecorderConfig::deserialize(section).map_err(D::Error::custom)
}

/// Секция `raw_scene` конфига запуска.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RawSceneSection {
    /// Каталог сцен (`<externalFilesDir>/raw-scenes`, его присылает Kotlin). `None` — каталога нет: сцену снять
    /// нечем, кнопка записи не взводится на сцену.
    pub directory: Option<PathBuf>,
    /// Параметры рекордера сцены: очередь, пределы объёма, таймауты. Длину разгона сюда писать нельзя: ключ
    /// `warm_up_ms` отвергается при чтении, её вписывает служба сцены на старте каждой сцены.
    #[serde(deserialize_with = "recorder_without_warm_up_key")]
    pub recorder: SceneRecorderConfig,
    /// Правило вычисления разгона: минимум и запас сверх памяти шумодава.
    pub warm_up: WarmUpSection,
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
    /// До какой частоты камеры в сцене можно держать тёплой соседнюю камеру (щипок и колесо зума меняют объектив без
    /// паузы). Выше — сосед холодный, и смена объектива даёт названный пропуск около 0,4 с (решение владельца
    /// 19.12.2026): два RAW-потока на 60 к/с отнимают у накопителя скорость, и сцена обрывалась потерей рекордера.
    pub warm_neighbour_up_to_fps: TargetFrameRate,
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
            warm_up: WarmUpSection::default(),
            // 30 кадров = полсекунды на 60 к/с: с запасом на ответ рендера и запись манифеста.
            boundary_margin_frames: 30,
            boundary_attempts: 4,
            boundary_answer_timeout_ms: 2_000,
            render_poll_ms: 2,
            // Свободное место меняется медленно; чаще читать накопитель незачем.
            readiness_refresh_ms: 5_000,
            stream_rebuild_timeout_ms: 4_000,
            stream_rebuild_poll_ms: 20,
            warm_neighbour_up_to_fps: thirty_fps(),
            // Как у видео: 48 кГц, два канала, 24 бита с откатом на 16.
            audio_sample_rate_hz: 48_000,
            audio_channel_count: 2,
            audio_prefer_24bit: true,
        }
    }
}

/// 30 к/с: на этой частоте сцена со щипком на телефоне проходит с запасом, на 60 — обрывалась в 3 попытках из 5.
fn thirty_fps() -> TargetFrameRate {
    const WARM_NEIGHBOUR_UP_TO_FPS: u32 = 30;
    match TargetFrameRate::new(WARM_NEIGHBOUR_UP_TO_FPS) {
        Ok(frame_rate) => frame_rate,
        Err(error) => unreachable!("умолчание {WARM_NEIGHBOUR_UP_TO_FPS} к/с вне диапазона: {error}"),
    }
}

/// Секция не годится.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum RawSceneConfigError {
    #[error("raw_scene.{field} = 0: значение должно быть больше нуля")]
    ZeroValue { field: &'static str },
    #[error("raw_scene.recorder: {0}")]
    Recorder(#[from] SceneRecorderConfigError),
    #[error("raw_scene.warm_up: {0}")]
    WarmUp(#[from] WarmUpError),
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
        self.warm_up.rule()?;
        Ok(())
    }

    pub(crate) fn boundary_answer_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.boundary_answer_timeout_ms))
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
            r#"{"directory": "/scenes", "boundary_attempts": 9, "recorder": {"queue_depth": 12}}"#,
        )
        .expect("частичная секция");
        assert_eq!(section.directory, Some(PathBuf::from("/scenes")));
        assert_eq!(section.boundary_attempts, 9);
        assert_eq!(section.recorder.queue_depth.get(), 12);
        assert_eq!(section.boundary_margin_frames, 30, "остальное — умолчания");
    }

    #[test]
    fn unknown_keys_are_errors_at_both_levels() {
        assert!(serde_json::from_str::<RawSceneSection>(r#"{"directroy": "/x"}"#).is_err());
        assert!(serde_json::from_str::<RawSceneSection>(r#"{"recorder": {"warm_up": 1}}"#).is_err());
    }

    #[test]
    fn warm_up_group_has_documented_defaults_and_builds_the_rule() {
        let section: RawSceneSection = serde_json::from_str("{}").expect("пустая секция");
        assert_eq!(
            section.warm_up,
            WarmUpSection {
                min_ms: 1_000,
                denoise_margin_frames: 4
            }
        );
        let rule = section.warm_up.rule().expect("умолчания допустимы");
        assert_eq!((rule.min_ms(), rule.denoise_margin_frames()), (1_000, 4));
    }

    #[test]
    fn warm_up_group_fields_override_defaults_one_by_one() {
        let only_min: RawSceneSection =
            serde_json::from_str(r#"{"warm_up": {"min_ms": 2500}}"#).expect("только минимум");
        assert_eq!(
            only_min.warm_up,
            WarmUpSection {
                min_ms: 2_500,
                denoise_margin_frames: 4
            }
        );
        let zero_margin: RawSceneSection =
            serde_json::from_str(r#"{"warm_up": {"denoise_margin_frames": 0}}"#).expect("запас 0");
        assert_eq!(
            zero_margin.warm_up,
            WarmUpSection {
                min_ms: 1_000,
                denoise_margin_frames: 0
            }
        );
        zero_margin.validate().expect("запас 0 допустим");
        assert!(serde_json::from_str::<RawSceneSection>(r#"{"warm_up": {"min": 1}}"#).is_err());
    }

    #[test]
    fn zero_warm_up_minimum_is_a_validation_error_naming_the_field() {
        let broken: RawSceneSection = serde_json::from_str(r#"{"warm_up": {"min_ms": 0}}"#).expect("читается");
        let error = broken.validate().expect_err("минимум 0 отвергается");
        assert_eq!(error, RawSceneConfigError::WarmUp(WarmUpError::ZeroMinimum));
        let text = error.to_string();
        assert!(text.contains("raw_scene.warm_up") && text.contains("min_ms"), "{text}");
    }

    #[test]
    fn the_old_recorder_warm_up_key_is_refused_with_a_pointer_to_the_new_group() {
        let error = serde_json::from_str::<RawSceneSection>(r#"{"recorder": {"warm_up_ms": 1500}}"#)
            .expect_err("ключ отвергается");
        let text = error.to_string();
        assert!(text.contains("raw_scene.recorder.warm_up_ms"), "{text}");
        assert!(text.contains("raw_scene.warm_up"), "{text}");
        assert!(
            text.contains("min_ms") && text.contains("denoise_margin_frames"),
            "{text}"
        );
        // Соседние ключи рекордера читаются как раньше, а опечатка в них по-прежнему ошибка рекордера.
        assert!(serde_json::from_str::<RawSceneSection>(r#"{"recorder": {"queue_depth": 3}}"#).is_ok());
        let typo = serde_json::from_str::<RawSceneSection>(r#"{"recorder": {"queue_dept": 3}}"#)
            .expect_err("опечатка отвергается");
        assert!(typo.to_string().contains("queue_dept"), "{typo}");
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
