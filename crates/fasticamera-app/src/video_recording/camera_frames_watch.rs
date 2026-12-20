//! Сторож «камера перестала отдавать кадры» во время записи видео (sim-04d, решение владельца 19.12.2026).
//!
//! После переворота новая камера может открыться и замолчать: движок считает, что поток идёт, заполнитель рендера
//! через 2 секунды умолкает, а звук пишется дальше. Получался файл со звуком и застывшим кадром до ручного стопа.
//! Сторож замечает, что рендер давно не обрабатывал ни одного НАСТОЯЩЕГО кадра камеры, и просит завершить запись с
//! причиной: файл сохраняется, экран показывает, что камера перестала отвечать.
//!
//! # Инварианты
//! * Признак жизни — счётчик кадров камеры, прошедших обработку (`ViewfinderCounters::frames_processed`). Размытые
//!   кадры-заполнители переворота его не двигают, поэтому сторож видит именно камеру, а не картинку в файле.
//! * На паузе отсчёт не идёт: файл не пишется, терять нечего. После продолжения срок начинается заново.
//! * Часов внутри нет: «сейчас» приходит параметром, поэтому правило проверяется без ожидания.

use std::time::Duration;

use serde::Deserialize;
use shell_contract::clock::BoottimeNanos;
use video_contract::VideoStopReason;

/// Самый короткий разумный срок: рендер сам держит размытый кадр до 2 с, а холодный переворот длится 0,3–0,5 с.
/// Срок короче оборвал бы запись раньше, чем рендер признал камеру зависшей.
const SHORTEST_TIMEOUT_MS: u32 = 2_500;
/// Срок по умолчанию (решение владельца): в десять раз дольше обычного переворота.
const DEFAULT_TIMEOUT_MS: u32 = 5_000;

/// Секция `camera.video_recording` конфига запуска: надзор за идущей записью.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct VideoRecordingConfig {
    /// Сколько миллисекунд подряд запись (не на паузе) может идти без единого кадра камеры, прежде чем она
    /// остановится сама и сохранит файл.
    pub no_camera_frames_timeout_ms: u32,
}

impl Default for VideoRecordingConfig {
    fn default() -> Self {
        Self {
            no_camera_frames_timeout_ms: DEFAULT_TIMEOUT_MS,
        }
    }
}

/// Почему секция `camera.video_recording` не принята.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VideoRecordingConfigError {
    #[error(
        "camera.video_recording.no_camera_frames_timeout_ms ({timeout_ms}) меньше {SHORTEST_TIMEOUT_MS}: обычный \
         переворот камеры оборвал бы запись"
    )]
    TimeoutShorterThanTransition { timeout_ms: u32 },
}

impl VideoRecordingConfig {
    /// Проверяет срок; ошибка называет поле.
    pub fn validate(&self) -> Result<(), VideoRecordingConfigError> {
        if self.no_camera_frames_timeout_ms < SHORTEST_TIMEOUT_MS {
            return Err(VideoRecordingConfigError::TimeoutShorterThanTransition {
                timeout_ms: self.no_camera_frames_timeout_ms,
            });
        }
        Ok(())
    }

    /// Тот же срок как длительность.
    pub fn no_camera_frames_timeout(&self) -> Duration {
        Duration::from_millis(u64::from(self.no_camera_frames_timeout_ms))
    }
}

/// Пишется ли файл прямо сейчас: на паузе отсутствие кадров ничего не портит.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FileWriting {
    Running,
    Paused,
}

/// Последний раз, когда камера была жива: значение счётчика и момент, когда сторож его увидел.
#[derive(Debug, Clone, Copy)]
struct LastSign {
    frames_processed: u64,
    seen_at: BoottimeNanos,
}

/// Надзор за кадрами камеры одной записи. Выключен, пока запись не начата.
#[derive(Debug, Clone, Copy)]
pub(super) struct CameraFramesWatch {
    timeout: Duration,
    last_sign: Option<LastSign>,
}

impl CameraFramesWatch {
    pub(super) fn new(config: VideoRecordingConfig) -> Self {
        Self {
            timeout: config.no_camera_frames_timeout(),
            last_sign: None,
        }
    }

    /// Кодер подключён: срок идёт с этого момента (камера, не давшая ни кадра с самого старта, тоже зависла).
    pub(super) fn begin(&mut self, now: BoottimeNanos, frames_processed: u64) {
        self.last_sign = Some(LastSign {
            frames_processed,
            seen_at: now,
        });
    }

    /// Запись закончилась: надзор выключен.
    pub(super) fn end(&mut self) {
        self.last_sign = None;
    }

    /// Опрос записи. `Some(причина)` — кадров камеры нет дольше срока, запись пора завершить. Без начатого надзора
    /// всегда `None`.
    pub(super) fn check(
        &mut self,
        now: BoottimeNanos,
        frames_processed: u64,
        writing: FileWriting,
    ) -> Option<VideoStopReason> {
        let last = self.last_sign.as_mut()?;
        // Счётчик сравнивается на РАЗЛИЧИЕ, а не на рост: после пересоздания рисовальщика он начинается с нуля.
        if writing == FileWriting::Paused || last.frames_processed != frames_processed {
            *last = LastSign {
                frames_processed,
                seen_at: now,
            };
            return None;
        }
        let silence = now.saturating_duration_since(last.seen_at);
        (silence >= self.timeout).then(|| VideoStopReason::CameraStreamError {
            detail: format!("камера не отдала ни одного кадра за {} мс", silence.as_millis()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START_NS: i64 = 1_000_000_000;

    fn at_ms(ms: i64) -> BoottimeNanos {
        BoottimeNanos::from_nanos(START_NS + ms * 1_000_000)
    }

    fn started() -> CameraFramesWatch {
        let mut watch = CameraFramesWatch::new(VideoRecordingConfig::default());
        watch.begin(at_ms(0), 100);
        watch
    }

    #[test]
    fn a_silent_camera_stops_the_recording_exactly_at_the_timeout_with_the_camera_reason() {
        let mut watch = started();
        assert_eq!(watch.check(at_ms(4_999), 100, FileWriting::Running), None);
        let reason = watch
            .check(at_ms(5_000), 100, FileWriting::Running)
            .expect("срок вышел");
        let VideoStopReason::CameraStreamError { detail } = reason else {
            panic!("молчит камера, а не кодер: {reason:?}");
        };
        assert!(detail.contains("5000"), "{detail}");
    }

    #[test]
    fn an_ordinary_flip_with_a_short_silence_never_stops_the_recording() {
        let mut watch = started();
        let mut frames = 100;
        for flip in 0..20 {
            let flip_start = flip * 2_000;
            // 500 мс без кадров (счётчик стоит, хотя заполнитель пишет файл), затем кадры пошли.
            assert_eq!(watch.check(at_ms(flip_start + 500), frames, FileWriting::Running), None);
            frames += 60;
            assert_eq!(
                watch.check(at_ms(flip_start + 1_000), frames, FileWriting::Running),
                None
            );
        }
    }

    #[test]
    fn a_pause_does_not_count_and_the_timeout_restarts_after_it() {
        let mut watch = started();
        assert_eq!(watch.check(at_ms(4_000), 100, FileWriting::Running), None);
        assert_eq!(watch.check(at_ms(60_000), 100, FileWriting::Paused), None);
        assert_eq!(
            watch.check(at_ms(64_000), 100, FileWriting::Running),
            None,
            "после продолжения срок идёт заново, а не с начала молчания"
        );
        assert!(watch.check(at_ms(65_000), 100, FileWriting::Running).is_some());
    }

    #[test]
    fn a_counter_that_restarts_from_zero_is_a_sign_of_life() {
        let mut watch = started();
        assert_eq!(watch.check(at_ms(4_900), 3, FileWriting::Running), None);
        assert_eq!(watch.check(at_ms(9_000), 3, FileWriting::Running), None);
    }

    #[test]
    fn without_a_recording_the_watch_is_silent() {
        let mut watch = CameraFramesWatch::new(VideoRecordingConfig::default());
        assert_eq!(watch.check(at_ms(100_000), 0, FileWriting::Running), None);
        watch.begin(at_ms(0), 0);
        watch.end();
        assert_eq!(watch.check(at_ms(100_000), 0, FileWriting::Running), None);
    }

    #[test]
    fn a_timeout_that_would_cut_an_ordinary_flip_is_refused_with_the_field_name() {
        let config: VideoRecordingConfig =
            serde_json::from_str(r#"{"no_camera_frames_timeout_ms": 2000}"#).expect("разбор");
        let error = config.validate().expect_err("слишком короткий срок");
        assert!(error.to_string().contains("no_camera_frames_timeout_ms"), "{error}");
        assert!(VideoRecordingConfig::default().validate().is_ok());
        assert!(
            serde_json::from_str::<VideoRecordingConfig>(r#"{"no_camera_frames_timeout": 5000}"#).is_err(),
            "опечатка в имени поля — отказ, а не молчаливое умолчание"
        );
    }
}
