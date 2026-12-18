//! Подписи RAW-сцены в верхней панели видео: плашка готовности в покое и капсула идущей сцены (`sim-04`, FR85).
//!
//! Модуль — чистые функции «факты → текст и вид»: `widget/video/top_bar.rs` только рисует то, что здесь решено.
//! Тексты — данные конфига экрана (`WidgetLayoutConfig::raw_scene_bar`), английские, как весь интерфейс; число
//! в подпись подставляется на место метки в шаблоне.
//!
//! # Округление
//! Остаток времени округляется ВВЕРХ: подпись не показывает ноль, пока время ещё есть, и доходит до нуля ровно в
//! конец. Ёмкость в покое («RAW · 16 s») — наоборот, вниз: «хватит на столько» не должно обещать лишнего.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::raw_scene::{RawSceneFacts, RawScenePhase, RawSceneReadiness};
use crate::white_config::first_character_outside_atlas;

/// Метка секунд в шаблонах `armed_template` (целые секунды) и `warm_up_template` (секунды с десятой долей).
pub const SECONDS_PLACEHOLDER: &str = "{seconds}";
/// Метка времени `м:сс` в шаблоне `recording_template`.
pub const TIME_PLACEHOLDER: &str = "{time}";

const MICROS_PER_SECOND: u64 = 1_000_000;
const MICROS_PER_TENTH: u64 = 100_000;
const SECONDS_PER_MINUTE: u64 = 60;

/// Ошибка текстов панели RAW-сцены.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RawSceneBarTextError {
    /// Текст пуст: плашка без слова была бы непонятной.
    #[error("текст панели RAW-сцены {field} пуст")]
    Empty { field: &'static str },
    /// В шаблоне нет метки, на место которой встаёт число.
    #[error("в шаблоне панели RAW-сцены {field} нет метки {placeholder}")]
    MissingPlaceholder {
        field: &'static str,
        placeholder: &'static str,
    },
    /// Символ вне запечённого атласа шрифта: такая подпись роняет кадр.
    #[error("в тексте панели RAW-сцены {field} есть символ {character:?} вне атласа шрифта")]
    OutsideAtlas { field: &'static str, character: char },
}

/// Тексты панели RAW-сцены.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RawSceneBarText {
    /// Плашка в покое, когда кнопка записи снимет сцену: вместо подписи формата. Метка [`SECONDS_PLACEHOLDER`] —
    /// целые секунды полезной части («RAW · 16 s»).
    pub armed_template: String,
    /// Капсула разгона. Метка [`SECONDS_PLACEHOLDER`] — оставшиеся секунды разгона с десятой долей («WARM-UP 2.1»).
    pub warm_up_template: String,
    /// Капсула полезной части. Метка [`TIME_PLACEHOLDER`] — оставшееся время `м:сс` («RAW 0:14»).
    pub recording_template: String,
    /// Капсула между нажатием записи и первыми фактами сцены (приложение ещё не подтвердило старт).
    pub starting_label: String,
}

impl Default for RawSceneBarText {
    fn default() -> Self {
        Self {
            armed_template: "RAW · {seconds} s".to_owned(),
            warm_up_template: "WARM-UP {seconds}".to_owned(),
            recording_template: "RAW {time}".to_owned(),
            starting_label: "RAW".to_owned(),
        }
    }
}

/// Какой цвет у капсулы идущей сцены.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawSceneCapsuleTone {
    /// Разгон: заметный не-красный цвет — «сцена ещё не готова, движение не начинай».
    WarmingUp,
    /// Полезная часть: красная капсула записи, как у обычного видео.
    Recording,
}

/// Капсула идущей сцены: подпись и цвет. Пауза и приглушение старта красит виджет по состоянию затвора.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawSceneCapsule {
    /// Подпись внутри капсулы.
    pub label: String,
    /// Цвет.
    pub tone: RawSceneCapsuleTone,
}

impl RawSceneBarText {
    /// Проверка текстов: не пусты, у шаблонов есть метка числа, все символы лежат в атласе.
    pub fn validate(&self) -> Result<(), RawSceneBarTextError> {
        let templates = [
            ("armed_template", &self.armed_template, SECONDS_PLACEHOLDER),
            ("warm_up_template", &self.warm_up_template, SECONDS_PLACEHOLDER),
            ("recording_template", &self.recording_template, TIME_PLACEHOLDER),
        ];
        for (field, template, placeholder) in templates {
            if !template.contains(placeholder) {
                return Err(RawSceneBarTextError::MissingPlaceholder { field, placeholder });
            }
            check_text(field, template)?;
        }
        check_text("starting_label", &self.starting_label)
    }

    /// Подпись плашки в покое; `None` — кнопка снимет обычное видео, плашка остаётся с подписью формата.
    pub fn armed_label(&self, readiness: RawSceneReadiness) -> Option<String> {
        match readiness {
            RawSceneReadiness::NotArmed => None,
            RawSceneReadiness::Armed { useful_capacity_us } => Some(self.armed_template.replace(
                SECONDS_PLACEHOLDER,
                &(useful_capacity_us / MICROS_PER_SECOND).to_string(),
            )),
        }
    }

    /// Капсула идущей сцены. `facts == None` — старт ещё не подтверждён фактами сцены.
    pub fn capsule(&self, facts: Option<RawSceneFacts>) -> RawSceneCapsule {
        match facts {
            None => RawSceneCapsule {
                label: self.starting_label.clone(),
                tone: RawSceneCapsuleTone::Recording,
            },
            Some(RawSceneFacts {
                phase: RawScenePhase::WarmingUp { remaining_us },
                ..
            }) => RawSceneCapsule {
                label: self
                    .warm_up_template
                    .replace(SECONDS_PLACEHOLDER, &warm_up_seconds(remaining_us)),
                tone: RawSceneCapsuleTone::WarmingUp,
            },
            Some(RawSceneFacts {
                phase: RawScenePhase::Recording,
                useful_remaining_us,
            }) => RawSceneCapsule {
                label: self
                    .recording_template
                    .replace(TIME_PLACEHOLDER, &minutes_and_seconds(useful_remaining_us)),
                tone: RawSceneCapsuleTone::Recording,
            },
        }
    }
}

/// Проверяет один текст: не пуст и целиком лежит в атласе.
fn check_text(field: &'static str, text: &str) -> Result<(), RawSceneBarTextError> {
    if text.trim().is_empty() {
        return Err(RawSceneBarTextError::Empty { field });
    }
    match first_character_outside_atlas(text) {
        Some(character) => Err(RawSceneBarTextError::OutsideAtlas { field, character }),
        None => Ok(()),
    }
}

/// Секунды разгона с одной десятой, округление вверх: «2.1», «0.1», в самом конце — «0.0».
fn warm_up_seconds(remaining_us: u64) -> String {
    let tenths = remaining_us.div_ceil(MICROS_PER_TENTH);
    format!("{}.{}", tenths / 10, tenths % 10)
}

/// Остаток полезной части как `м:сс`, секунды округлены вверх: «0:14», «1:05».
fn minutes_and_seconds(remaining_us: u64) -> String {
    let seconds = remaining_us.div_ceil(MICROS_PER_SECOND);
    format!("{}:{:02}", seconds / SECONDS_PER_MINUTE, seconds % SECONDS_PER_MINUTE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text() -> RawSceneBarText {
        RawSceneBarText::default()
    }

    #[test]
    fn without_a_ready_scene_the_format_label_stays_and_a_ready_scene_shows_whole_seconds_rounded_down() {
        assert_eq!(text().armed_label(RawSceneReadiness::NotArmed), None);
        let armed = |useful_capacity_us| text().armed_label(RawSceneReadiness::Armed { useful_capacity_us });
        assert_eq!(armed(16_000_000).as_deref(), Some("RAW · 16 s"));
        assert_eq!(
            armed(16_999_999).as_deref(),
            Some("RAW · 16 s"),
            "вниз: не обещаем лишнего"
        );
        assert_eq!(armed(0).as_deref(), Some("RAW · 0 s"));
    }

    #[test]
    fn warm_up_shows_tenths_rounded_up_and_reaches_zero_only_at_the_end() {
        let label = |remaining_us| {
            text()
                .capsule(Some(RawSceneFacts {
                    phase: RawScenePhase::WarmingUp { remaining_us },
                    useful_remaining_us: 16_000_000,
                }))
                .label
        };
        assert_eq!(label(2_100_000), "WARM-UP 2.1");
        assert_eq!(label(2_050_000), "WARM-UP 2.1", "вверх: 2.05 с — ещё 2.1");
        assert_eq!(label(3_000_000), "WARM-UP 3.0");
        assert_eq!(label(1), "WARM-UP 0.1", "пока осталась хоть доля, ноль не показываем");
        assert_eq!(label(0), "WARM-UP 0.0");
    }

    #[test]
    fn the_useful_part_shows_minutes_and_seconds_rounded_up() {
        let label = |useful_remaining_us| {
            text()
                .capsule(Some(RawSceneFacts {
                    phase: RawScenePhase::Recording,
                    useful_remaining_us,
                }))
                .label
        };
        assert_eq!(label(14_000_000), "RAW 0:14");
        assert_eq!(label(13_000_001), "RAW 0:14", "вверх: тринадцать с копейкой — ещё 0:14");
        assert_eq!(label(65_000_000), "RAW 1:05");
        assert_eq!(label(1), "RAW 0:01");
        assert_eq!(label(0), "RAW 0:00");
    }

    #[test]
    fn warm_up_has_its_own_tone_and_the_useful_part_and_the_unconfirmed_start_are_recording_tone() {
        let tone = |facts| text().capsule(facts).tone;
        assert_eq!(
            tone(Some(RawSceneFacts {
                phase: RawScenePhase::WarmingUp { remaining_us: 1 },
                useful_remaining_us: 1,
            })),
            RawSceneCapsuleTone::WarmingUp
        );
        assert_eq!(
            tone(Some(RawSceneFacts {
                phase: RawScenePhase::Recording,
                useful_remaining_us: 1,
            })),
            RawSceneCapsuleTone::Recording
        );
        assert_eq!(tone(None), RawSceneCapsuleTone::Recording);
        assert_eq!(text().capsule(None).label, "RAW", "до подтверждения — короткая подпись");
    }

    #[test]
    fn default_texts_are_valid_and_broken_ones_are_named() {
        assert_eq!(text().validate(), Ok(()));
        let no_placeholder = RawSceneBarText {
            warm_up_template: "WARM-UP".to_owned(),
            ..text()
        };
        assert_eq!(
            no_placeholder.validate(),
            Err(RawSceneBarTextError::MissingPlaceholder {
                field: "warm_up_template",
                placeholder: SECONDS_PLACEHOLDER
            })
        );
        let empty = RawSceneBarText {
            starting_label: "  ".to_owned(),
            ..text()
        };
        assert_eq!(
            empty.validate(),
            Err(RawSceneBarTextError::Empty {
                field: "starting_label"
            })
        );
        let outside_atlas = RawSceneBarText {
            recording_template: "RAW \u{2603} {time}".to_owned(),
            ..text()
        };
        assert_eq!(
            outside_atlas.validate(),
            Err(RawSceneBarTextError::OutsideAtlas {
                field: "recording_template",
                character: '\u{2603}'
            })
        );
    }
}
