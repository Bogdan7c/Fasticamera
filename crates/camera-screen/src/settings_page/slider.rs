//! Числовые ползунки страницы `Settings → Video ›`: какое значение под какой долей дорожки, как оно пишется на
//! экране и что значит число, введённое с клавиатуры.
//!
//! # Границы
//! * [`SliderTarget`] — какой параметр крутит строка; [`SliderValue`] — допустимое значение этого параметра.
//!   Диапазоны — только из `video-contract` (`ManualBitrateMbps::{MIN, MAX}` и т.п.): своих чисел здесь нет.
//! * Шаг дорожки (5 Мбит/с, 5 %, 1 дБ) — свойство экрана: перетаскивание даёт «круглые» значения, клавиатура — любые
//!   целые в диапазоне.
//! * Ввод с клавиатуры (решение владельца 09.12.2026, пункт B): пусто — отмена без изменений, не число — уведомление,
//!   вне диапазона — прижать к ближайшей границе и сказать об этом ([`KeyboardEntry`]).

use settings_contract::{SettingChange, VideoSettings};
use shell_contract::text_input::TextPurpose;
use video_contract::{AudioGainDb, BitratePreset, Clamped, ManualBitrateMbps, RangeClamp, StabilizationSensitivity};

use super::video_text::VideoValueTexts;

/// Шаг дорожки ручного битрейта при перетаскивании, Мбит/с.
const MANUAL_BITRATE_SLIDER_STEP_MBPS: i64 = 5;
/// Шаг дорожки чувствительности стабилизации при перетаскивании, проценты.
const SENSITIVITY_SLIDER_STEP_PERCENT: i64 = 5;
/// Шаг дорожки усиления звука при перетаскивании, дБ.
const AUDIO_GAIN_SLIDER_STEP_DB: i64 = 1;
/// Место числа в шаблонах подписей (`"{value} Mbps"`, `"Maximum {value}."`).
pub(crate) const VALUE_PLACEHOLDER: &str = "{value}";

/// Числовой ползунок прямо внутри строки списка (перетаскивание + тап по значению для клавиатуры).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SliderTarget {
    /// Ручной битрейт видео (диапазон `ManualBitrateMbps`; шаг дорожки 5 Мбит/с).
    VideoManualBitrateMbps,
    /// Чувствительность стабилизатора (диапазон `StabilizationSensitivity`; шаг дорожки 5).
    VideoStabilizationSensitivity,
    /// Ручное усиление звука DSP (диапазон `AudioGainDb`; шаг 1 дБ).
    VideoAudioGainDb,
}

/// Допустимое значение одного из ползунков.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SliderValue {
    /// Ручной битрейт.
    ManualBitrate(ManualBitrateMbps),
    /// Чувствительность стабилизации.
    Sensitivity(StabilizationSensitivity),
    /// Усиление звука.
    AudioGain(AudioGainDb),
}

/// Что значит текст, введённый с клавиатуры.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardEntry {
    /// Пусто: отмена без изменений.
    Empty,
    /// Не целое число: значение не меняется, пользователь видит уведомление.
    NotANumber,
    /// Число; если было вне диапазона — прижато к границе (`clamp` говорит, к какой).
    Number(Clamped<SliderValue>),
}

/// Границы и шаг параметра в целых единицах (Мбит/с, проценты, дБ).
#[derive(Debug, Clone, Copy)]
struct SliderRange {
    min: i64,
    max: i64,
    step: i64,
}

impl SliderTarget {
    /// Значение этого параметра в живом снимке видео-настроек (ручной битрейт без ручного пресета — умолчание словаря).
    pub fn current_value(self, video: &VideoSettings) -> SliderValue {
        match self {
            Self::VideoManualBitrateMbps => SliderValue::ManualBitrate(match video.bitrate_preset {
                BitratePreset::ManualMbps(value) => value,
                _ => ManualBitrateMbps::default(),
            }),
            Self::VideoStabilizationSensitivity => SliderValue::Sensitivity(video.stabilization.sensitivity),
            Self::VideoAudioGainDb => SliderValue::AudioGain(video.audio.dsp.gain_db),
        }
    }

    /// Значение под долей дорожки `0.0..=1.0`, округлённое до шага дорожки (неконечная доля — левый край).
    pub fn value_at_fraction(self, fraction: f32) -> SliderValue {
        let range = self.range();
        let fraction = if fraction.is_finite() {
            f64::from(fraction.clamp(0.0, 1.0))
        } else {
            0.0
        };
        let raw = range.min as f64 + fraction * (range.max - range.min) as f64;
        // До ближайшего кратного шагу; края диапазона прижимают (у битрейта `0` → минимум `1`).
        let stepped = (raw / range.step as f64).round() as i64 * range.step;
        self.clamped(stepped).value
    }

    /// Разбор текста с клавиатуры: пусто — отмена, не целое — уведомление, вне диапазона — прижать к границе.
    pub fn keyboard_entry(self, raw: &str) -> KeyboardEntry {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return KeyboardEntry::Empty;
        }
        match parse_whole_number(trimmed) {
            Some(number) => KeyboardEntry::Number(self.clamped(number)),
            None => KeyboardEntry::NotANumber,
        }
    }

    /// Назначение системного диалога клавиатуры для этого параметра.
    pub const fn text_purpose(self) -> TextPurpose {
        match self {
            Self::VideoManualBitrateMbps => TextPurpose::VideoManualBitrateMbps,
            Self::VideoStabilizationSensitivity => TextPurpose::VideoStabilizationSensitivity,
            Self::VideoAudioGainDb => TextPurpose::VideoAudioGainDb,
        }
    }

    /// Ползунок, для которого открывается диалог с назначением `purpose` (`None` — диалог не числовой).
    ///
    /// Нужен владельцу диалога (приложению): предел длины поля берётся из [`Self::max_chars`], а не дублируется.
    pub const fn for_text_purpose(purpose: TextPurpose) -> Option<Self> {
        match purpose {
            TextPurpose::VideoManualBitrateMbps => Some(Self::VideoManualBitrateMbps),
            TextPurpose::VideoStabilizationSensitivity => Some(Self::VideoStabilizationSensitivity),
            TextPurpose::VideoAudioGainDb => Some(Self::VideoAudioGainDb),
            TextPurpose::NewPresetName | TextPurpose::RenamePreset => None,
        }
    }

    /// Предел длины ввода: самая длинная граница диапазона со знаком (`"220"`, `"100"`, `"-24"`/`"+24"`).
    pub fn max_chars(self) -> u32 {
        let range = self.range();
        let signed_width = |value: i64| -> usize {
            let digits = value.unsigned_abs().to_string().len();
            // У знакового параметра пользователь может набрать и «+», и «-»: место под знак есть всегда.
            if range.min < 0 { digits + 1 } else { digits }
        };
        let widest = signed_width(range.min).max(signed_width(range.max));
        u32::try_from(widest).unwrap_or(u32::MAX)
    }

    /// Начальный текст в поле диалога: текущее число без единиц.
    pub fn initial_input_text(self, video: &VideoSettings) -> String {
        self.current_value(video).plain_number().to_string()
    }

    /// Прижимает целое к диапазону параметра (единственный источник диапазона — newtype `video-contract`).
    fn clamped(self, number: i64) -> Clamped<SliderValue> {
        match self {
            Self::VideoManualBitrateMbps => {
                map_clamped(ManualBitrateMbps::clamped_from(number), SliderValue::ManualBitrate)
            }
            Self::VideoStabilizationSensitivity => {
                map_clamped(StabilizationSensitivity::clamped_from(number), SliderValue::Sensitivity)
            }
            Self::VideoAudioGainDb => map_clamped(AudioGainDb::clamped_from(number), SliderValue::AudioGain),
        }
    }

    fn range(self) -> SliderRange {
        match self {
            Self::VideoManualBitrateMbps => SliderRange {
                min: i64::from(ManualBitrateMbps::MIN.value()),
                max: i64::from(ManualBitrateMbps::MAX.value()),
                step: MANUAL_BITRATE_SLIDER_STEP_MBPS,
            },
            Self::VideoStabilizationSensitivity => SliderRange {
                min: i64::from(StabilizationSensitivity::MIN.value()),
                max: i64::from(StabilizationSensitivity::MAX.value()),
                step: SENSITIVITY_SLIDER_STEP_PERCENT,
            },
            Self::VideoAudioGainDb => SliderRange {
                min: i64::from(AudioGainDb::MIN.value()),
                max: i64::from(AudioGainDb::MAX.value()),
                step: AUDIO_GAIN_SLIDER_STEP_DB,
            },
        }
    }
}

impl SliderValue {
    /// Параметр, к которому относится значение.
    pub const fn target(self) -> SliderTarget {
        match self {
            Self::ManualBitrate(_) => SliderTarget::VideoManualBitrateMbps,
            Self::Sensitivity(_) => SliderTarget::VideoStabilizationSensitivity,
            Self::AudioGain(_) => SliderTarget::VideoAudioGainDb,
        }
    }

    /// Изменение настройки, которое ставит это значение.
    pub fn change(self) -> SettingChange {
        match self {
            Self::ManualBitrate(mbps) => SettingChange::VideoBitratePreset(BitratePreset::ManualMbps(mbps)),
            Self::Sensitivity(sensitivity) => SettingChange::VideoStabilizationSensitivity(sensitivity),
            Self::AudioGain(gain) => SettingChange::VideoAudioGainDb(gain),
        }
    }

    /// Доля дорожки `0.0..=1.0`, на которой стоит ручка для этого значения.
    pub fn fraction(self) -> f32 {
        let range = self.target().range();
        let span = (range.max - range.min) as f32;
        if span <= 0.0 {
            return 0.0;
        }
        ((self.plain_number() - range.min) as f32 / span).clamp(0.0, 1.0)
    }

    /// Подпись значения на плашке строки (`"120 Mbps"`, `"35%"`, `"+6 dB"`) по шаблонам текстов.
    pub fn value_text(self, values: &VideoValueTexts) -> String {
        let (template, number) = match self {
            Self::ManualBitrate(mbps) => (&values.manual_bitrate_value, mbps.value().to_string()),
            Self::Sensitivity(sensitivity) => (&values.sensitivity_value, sensitivity.value().to_string()),
            Self::AudioGain(gain) => {
                let db = gain.value();
                // Положительное усиление со знаком «+», как на пультах: «+6 dB» отличимо от «6 dB» ослабления.
                let signed = if db > 0 { format!("+{db}") } else { db.to_string() };
                (&values.audio_gain_value, signed)
            }
        };
        fill_value(template, &number)
    }

    /// Число без единиц (для поля ввода и расчётов).
    fn plain_number(self) -> i64 {
        match self {
            Self::ManualBitrate(mbps) => i64::from(mbps.value()),
            Self::Sensitivity(sensitivity) => i64::from(sensitivity.value()),
            Self::AudioGain(gain) => i64::from(gain.value()),
        }
    }
}

/// Подставляет `value` в шаблон с [`VALUE_PLACEHOLDER`] (шаблон без места под число возвращается как есть).
pub(crate) fn fill_value(template: &str, value: &str) -> String {
    template.replace(VALUE_PLACEHOLDER, value)
}

/// Переводит зажатый newtype в зажатое значение ползунка, сохраняя сведения о зажиме.
fn map_clamped<T>(clamped: Clamped<T>, wrap: impl FnOnce(T) -> SliderValue) -> Clamped<SliderValue> {
    Clamped {
        value: wrap(clamped.value),
        clamp: clamped.clamp,
    }
}

/// Целое со знаком или без. Слишком длинное число (переполнение `i64`) — тоже число, просто огромное: его прижмёт
/// граница диапазона, а не «не число».
fn parse_whole_number(text: &str) -> Option<i64> {
    if let Ok(number) = text.parse::<i64>() {
        return Some(number);
    }
    let (negative, digits) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(if negative { i64::MIN } else { i64::MAX })
}

/// Какая граница прижала число (для уведомления); `None` — число было в диапазоне.
pub(crate) fn clamp_edge(clamp: RangeClamp) -> Option<ClampEdge> {
    match clamp {
        RangeClamp::WithinRange => None,
        RangeClamp::RaisedToMinimum => Some(ClampEdge::Minimum),
        RangeClamp::LoweredToMaximum => Some(ClampEdge::Maximum),
    }
}

/// Граница диапазона, к которой прижали введённое число.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClampEdge {
    /// Число было меньше минимума.
    Minimum,
    /// Число было больше максимума.
    Maximum,
}
