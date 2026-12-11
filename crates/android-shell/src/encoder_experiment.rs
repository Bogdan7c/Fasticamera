//! Переключатели видеокодера для замеров на телефоне: максимум B-кадров и способ записи пакетов в муксер.
//!
//! Как и [`encoder_operating_rate`](crate::encoder_operating_rate), это параметры запуска для A/B без пересборки
//! (`device-smoke.sh --encoder-max-b-frames N`, `--encoder-muxer-write inline|decoupled`). Умолчания повторяют
//! поведение приложения без параметров: ключ B-кадров в формат кодера не кладётся, запись в муксер идёт на потоке
//! слива кодера.
//!
//! Модуль — единственный владелец правил: допустимый предел, различие «не задано» и «задано нулём», коды на шве JNI.
//! Провод (`video_recorder_wire`) просит у него готовые целые числа и сам их не придумывает.
//!
//! Нейтральный модуль (собирается и тестируется на ПК).

use serde::{Deserialize, Serialize};

/// Наибольшее допустимое число B-кадров между опорными. Аппаратные кодеры телефона берут единицы; выше четырёх
/// настройка теряет смысл для замера, а значение, пришедшее по опечатке, должно отвергаться громко.
pub const MAX_B_FRAMES_LIMIT: u32 = 4;

/// Число B-кадров `0..=`[`MAX_B_FRAMES_LIMIT`]: явно заказанный предел (`0` — запрет B-кадров).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BFrameLimit(u32);

impl BFrameLimit {
    /// Сколько B-кадров между опорными заказано.
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Что просить у кодера про B-кадры (`MediaFormat.KEY_MAX_B_FRAMES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EncoderMaxBFrames {
    /// Ключ в формат не кладётся: решает драйвер (поведение приложения всегда, пока параметр запуска не задан).
    #[default]
    NotSet,
    /// Ключ кладётся с заданным значением; `0` — явный запрет B-кадров.
    Limit(BFrameLimit),
}

/// Присланное значение вне допустимых пределов: запуск отвергается громко, а не подменяется молча.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EncoderExperimentError {
    #[error("encoder_max_b_frames = {value}: нужно целое от 0 до {MAX_B_FRAMES_LIMIT}")]
    MaxBFramesOutOfRange { value: u32 },
}

impl EncoderMaxBFrames {
    /// Значение на шве JNI, которым Rust говорит Kotlin «ключ не класть». Повторяет
    /// `EncoderExperiment.MAX_B_FRAMES_NOT_SET` в `EncoderExperiment.kt` (сверяет тест `test_jni_signatures.py`).
    pub const NOT_SET_WIRE_VALUE: i32 = -1;

    /// Собирает намерение из значения конфига: поля нет — [`Self::NotSet`], число в пределах — [`Self::Limit`].
    pub const fn from_config(requested: Option<u32>) -> Result<Self, EncoderExperimentError> {
        match requested {
            None => Ok(Self::NotSet),
            Some(value) if value <= MAX_B_FRAMES_LIMIT => Ok(Self::Limit(BFrameLimit(value))),
            Some(value) => Err(EncoderExperimentError::MaxBFramesOutOfRange { value }),
        }
    }

    /// Заказанный предел для отчётов (`None` — не задано).
    pub const fn requested_limit(self) -> Option<u32> {
        match self {
            Self::NotSet => None,
            Self::Limit(limit) => Some(limit.get()),
        }
    }

    /// Число для JNI: заказанный предел либо [`Self::NOT_SET_WIRE_VALUE`].
    pub const fn wire_value(self) -> i32 {
        match self {
            Self::NotSet => Self::NOT_SET_WIRE_VALUE,
            // Предел не выше `MAX_B_FRAMES_LIMIT` (проверено при сборке значения), в `i32` всегда помещается.
            Self::Limit(limit) => limit.get() as i32,
        }
    }
}

/// Как записывать сжатые видеопакеты в `MediaMuxer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncoderMuxerWrite {
    /// Поток слива кодера сам пишет в муксер до возврата буфера кодеру (поведение приложения всегда).
    #[default]
    Inline,
    /// Поток слива копирует сжатый пакет в ограниченную очередь и сразу возвращает буфер, пишет отдельный поток.
    Decoupled,
}

impl EncoderMuxerWrite {
    /// Код на шве JNI; повторяет `MuxerWriteMode.wireCode` в `EncoderExperiment.kt` (числа менять только вместе).
    pub const fn wire_code(self) -> i32 {
        match self {
            Self::Inline => 0,
            Self::Decoupled => 1,
        }
    }

    /// Имя режима, как оно пишется в параметре запуска, отчёте и журнале.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Inline => "inline",
            Self::Decoupled => "decoupled",
        }
    }
}

/// Все переключатели кодера из конфига запуска. Умолчание — поведение приложения без параметров.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EncoderExperiment {
    pub max_b_frames: EncoderMaxBFrames,
    pub muxer_write: EncoderMuxerWrite,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_requested_means_the_key_is_not_set_and_the_write_is_inline() {
        let defaults = EncoderExperiment::default();

        assert_eq!(defaults.max_b_frames, EncoderMaxBFrames::NotSet);
        assert_eq!(
            defaults.max_b_frames.wire_value(),
            EncoderMaxBFrames::NOT_SET_WIRE_VALUE
        );
        assert_eq!(defaults.max_b_frames.requested_limit(), None);
        assert_eq!(defaults.muxer_write, EncoderMuxerWrite::Inline);
        assert_eq!(defaults.muxer_write.wire_code(), 0);
    }

    #[test]
    fn zero_b_frames_is_an_explicit_request_different_from_not_set() {
        let zero = EncoderMaxBFrames::from_config(Some(0)).expect("ноль допустим");

        assert_ne!(
            zero,
            EncoderMaxBFrames::NotSet,
            "ноль — явный запрет, а не отсутствие параметра"
        );
        assert_eq!(zero.requested_limit(), Some(0));
        assert_eq!(zero.wire_value(), 0);
        assert_ne!(zero.wire_value(), EncoderMaxBFrames::NOT_SET_WIRE_VALUE);
    }

    #[test]
    fn every_value_up_to_the_limit_reaches_the_wire_unchanged() {
        for value in 0..=MAX_B_FRAMES_LIMIT {
            let requested = EncoderMaxBFrames::from_config(Some(value)).expect("в пределах");
            assert_eq!(requested.requested_limit(), Some(value));
            assert_eq!(i64::from(requested.wire_value()), i64::from(value));
        }
    }

    #[test]
    fn a_value_above_the_limit_is_refused_naming_the_field_and_the_range() {
        for value in [MAX_B_FRAMES_LIMIT + 1, 100, u32::MAX] {
            let error = EncoderMaxBFrames::from_config(Some(value)).expect_err("вне предела");
            assert_eq!(error, EncoderExperimentError::MaxBFramesOutOfRange { value });
            let message = error.to_string();
            assert!(message.contains("encoder_max_b_frames"), "{message}");
            assert!(message.contains(&value.to_string()), "{message}");
            assert!(message.contains(&MAX_B_FRAMES_LIMIT.to_string()), "{message}");
        }
    }

    #[test]
    fn the_muxer_write_modes_have_distinct_wire_codes_and_labels() {
        assert_eq!(EncoderMuxerWrite::Inline.wire_code(), 0);
        assert_eq!(EncoderMuxerWrite::Decoupled.wire_code(), 1);
        assert_eq!(EncoderMuxerWrite::Inline.label(), "inline");
        assert_eq!(EncoderMuxerWrite::Decoupled.label(), "decoupled");
    }

    #[test]
    fn the_muxer_write_is_read_from_and_written_as_its_label() {
        for mode in [EncoderMuxerWrite::Inline, EncoderMuxerWrite::Decoupled] {
            let json = serde_json::to_string(&mode).expect("сериализуется");
            assert_eq!(json, format!("\"{}\"", mode.label()));
            assert_eq!(
                serde_json::from_str::<EncoderMuxerWrite>(&json).expect("читается"),
                mode
            );
        }
        assert!(serde_json::from_str::<EncoderMuxerWrite>("\"threaded\"").is_err());
        assert!(serde_json::from_str::<EncoderMuxerWrite>("\"Inline\"").is_err());
    }
}
