//! Переключатель замера «подсказка системе о работе шага видео» (ADPF), сессия video 11a, пакет P7.
//!
//! # Зачем
//! На телефоне шаг видео 4K60 занимает на GPU 12–13,6 мс при занятости 81–90 %, хотя на стенде насыщения
//! (GPU на максимальной частоте) та же цепочка стоит 11,3 мс. Гипотеза: управление частотой GPU держит занятость
//! около 75–90 % и ради этого понижает частоту, оставляя кадру мало запаса. Частоту без root не прочитать, поэтому
//! гипотезу проверяют так: приложение честно сообщает системе длительность работы над кадром видео через ADPF с
//! целью НИЖЕ фактической (система должна поднять частоты), а владелец сравнивает «с подсказкой / без» по
//! миллисекундам шага и занятости GPU.
//!
//! Это ИНСТРУМЕНТ ЗАМЕРА, а не продуктовая настройка: по умолчанию подсказка выключена. Включить её в продукте
//! можно только отдельным решением после замера на телефоне.
//!
//! # Формат в JSON (`render.video_path_ab.performance_hint`)
//! * `"off"` — подсказки нет (умолчание);
//! * `{"video_step": {"target_fraction": 0.63}}` — единица работы ADPF — шаг видео; цель = период кадра камеры ×
//!   `target_fraction`. Доля вне `[0,3; 1,0]` — отказ разбора конфига: опечатка не должна тихо дать другой замер.

use serde::{Deserialize, Serialize};

/// Наименьшая доля периода для цели: меньше — система держала бы максимальные частоты почти всегда, а замер
/// перестал бы отличаться от «насыщения».
pub const MIN_VIDEO_STEP_TARGET_FRACTION: f64 = 0.3;
/// Наибольшая доля периода для цели: цель длиннее периода кадра бессмысленна (кадр уже опоздал бы).
pub const MAX_VIDEO_STEP_TARGET_FRACTION: f64 = 1.0;

/// Доля периода кадра камеры, которую просим у системы как цель длительности шага видео. Значение проверено при
/// создании: `NaN` и выход за `[MIN, MAX]` невозможны.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct VideoStepTargetFraction(f64);

/// Доля цели вне допустимого диапазона (или не число).
#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
#[error(
    "video_path_ab.performance_hint.video_step.target_fraction должен лежать в [{MIN_VIDEO_STEP_TARGET_FRACTION}, {MAX_VIDEO_STEP_TARGET_FRACTION}], а не {0}"
)]
pub struct VideoStepTargetFractionOutOfRange(pub f64);

impl VideoStepTargetFraction {
    /// Проверяет долю. `contains` ложно и для `NaN`: не-число отвергается.
    pub fn new(fraction: f64) -> Result<Self, VideoStepTargetFractionOutOfRange> {
        if (MIN_VIDEO_STEP_TARGET_FRACTION..=MAX_VIDEO_STEP_TARGET_FRACTION).contains(&fraction) {
            Ok(Self(fraction))
        } else {
            Err(VideoStepTargetFractionOutOfRange(fraction))
        }
    }

    /// Доля как число (всегда в допустимом диапазоне).
    pub const fn get(self) -> f64 {
        self.0
    }
}

impl TryFrom<f64> for VideoStepTargetFraction {
    type Error = VideoStepTargetFractionOutOfRange;

    fn try_from(fraction: f64) -> Result<Self, Self::Error> {
        Self::new(fraction)
    }
}

impl From<VideoStepTargetFraction> for f64 {
    fn from(fraction: VideoStepTargetFraction) -> Self {
        fraction.get()
    }
}

// `NaN` в долю не попадает (см. `new`), поэтому равенство рефлексивно и `Eq` честен: он нужен, чтобы конфиг и
// статус видеопути оставались `Eq`.
impl Eq for VideoStepTargetFraction {}

/// Подсказывать ли системе о работе шага видео (переключатель замера).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum VideoPerformanceHint {
    /// Подсказки по шагам видео нет: поведение как до P7 (продукт).
    #[default]
    Off,
    /// Пока видеопуть взведён, единица работы ADPF — шаг видео (кадр камеры): фактическая длительность = время
    /// GPU шага + CPU шага, период = период кадров камеры, цель = период × `target_fraction`.
    VideoStep {
        /// Доля периода кадра камеры, которую просим как цель.
        target_fraction: VideoStepTargetFraction,
    },
}

impl VideoPerformanceHint {
    /// Включена ли подсказка по шагам видео.
    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str) -> Result<VideoPerformanceHint, serde_json::Error> {
        serde_json::from_str(json)
    }

    #[test]
    fn the_default_is_off_and_the_documented_json_forms_are_read() {
        assert_eq!(VideoPerformanceHint::default(), VideoPerformanceHint::Off);
        assert_eq!(parse(r#""off""#).unwrap(), VideoPerformanceHint::Off);
        let hint = parse(r#"{"video_step":{"target_fraction":0.63}}"#).unwrap();
        assert_eq!(
            hint,
            VideoPerformanceHint::VideoStep {
                target_fraction: VideoStepTargetFraction::new(0.63).unwrap()
            }
        );
        assert!(hint.is_enabled());
        assert!(!VideoPerformanceHint::Off.is_enabled());
    }

    #[test]
    fn the_value_survives_a_round_trip_through_the_report_form() {
        let hint = parse(r#"{"video_step":{"target_fraction":0.63}}"#).unwrap();
        let text = serde_json::to_string(&hint).unwrap();
        assert_eq!(text, r#"{"video_step":{"target_fraction":0.63}}"#);
        assert_eq!(serde_json::to_string(&VideoPerformanceHint::Off).unwrap(), r#""off""#);
    }

    #[test]
    fn fractions_on_the_boundaries_are_accepted_and_just_outside_are_refused_at_parse_time() {
        for ok in ["0.3", "1.0", "1"] {
            assert!(
                parse(&format!(r#"{{"video_step":{{"target_fraction":{ok}}}}}"#)).is_ok(),
                "{ok}"
            );
        }
        for bad in ["0.29", "1.01", "0", "-0.5", "2"] {
            assert!(
                parse(&format!(r#"{{"video_step":{{"target_fraction":{bad}}}}}"#)).is_err(),
                "{bad}"
            );
        }
        assert!(VideoStepTargetFraction::new(f64::NAN).is_err(), "не-число отвергается");
    }

    #[test]
    fn unknown_names_and_misspelled_keys_are_refused() {
        for bad in [
            r#""on""#,
            r#"{"video_step":{}}"#,
            r#"{"video_step":{"fraction":0.5}}"#,
            r#"{"video_step":{"target_fraction":0.5,"extra":1}}"#,
            r#"{"screen":{"target_fraction":0.5}}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
