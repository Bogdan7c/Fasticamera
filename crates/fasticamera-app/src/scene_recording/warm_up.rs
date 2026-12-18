//! Длина разгона RAW-сцены: вычисляется, а не задаётся числом (решение владельца 18.12, FR94).
//!
//! Разгон нужен, чтобы к полезной части сцены память алгоритмов успела набраться заново после сброса на границе
//! (FR85). Замеры на телефоне: шумодав набирает полную память за столько кадров, сколько его предел накопления;
//! автоэкспозиция сходится примерно за 15 кадров; стабилизатору нужно окно 0,6 с и 4 кадра «взгляда вперёд» — всё
//! это короче шумодава или умещается в минимум. Поэтому правило одно:
//!
//! ```text
//! разгон = max(минимум, (самая длинная память шумодава в кадрах + запас в кадрах) × период кадра)
//! ```
//!
//! # Почему память берётся по ВСЕМ силам шумодава
//! Силу шумодава («мягко / стандарт / сильно») может сменить автоматическая политика прямо посреди сцены. Разгон
//! обязан покрыть худший случай, поэтому берётся максимум предела накопления по всем трём силам, а не по той, что
//! включена на старте.
//!
//! # Что здесь и чего нет
//! Модуль чистый: ни ввода-вывода, ни чтения портов. Входы (частоту кадров и память шумодава) собирает служба
//! сцены на старте; результат — [`WarmUpPlan`], который служба вписывает в конфиг рекордера этой сцены, отдаёт
//! экрану и записывает в журнал вместе с причиной и входами.

use std::num::NonZeroU32;
use std::time::Duration;

use thiserror::Error;

/// Миллисекунд в секунде: длина разгона считается целыми миллисекундами (так её хранит рекордер).
const MILLIS_PER_SECOND: u64 = 1_000;

/// Входы правила разгона не годятся.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum WarmUpError {
    /// Минимум разгона равен нулю: разгон без минимума не страхует ни от чего, кроме шумодава.
    #[error("min_ms = 0: минимальная длина разгона должна быть больше нуля")]
    ZeroMinimum,
    /// Частота кадров сцены равна нулю: период кадра не определён.
    #[error("частота кадров сцены равна нулю: период кадра не определён")]
    ZeroFrameRate,
    /// Предел накопления шумодава не число кадров (не конечен, меньше одного или не помещается в счётчик).
    #[error("предел накопления шумодава {frames} кадров не годится: нужно конечное число от 1 до {max}")]
    InvalidMemoryLimit { frames: f32, max: u32 },
    /// Вычисленный разгон не помещается в миллисекунды рекордера (`u32`).
    #[error("разгон в {frames} кадров на {frames_per_second} к/с не помещается в миллисекунды рекордера")]
    TooLong { frames: u64, frames_per_second: u32 },
}

/// Частота кадров сцены, к/с. Ноль невозможен: из неё считается период кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SceneFrameRate(NonZeroU32);

impl SceneFrameRate {
    /// Частота из числа кадров в секунду; ноль — ошибка, а не «очень медленно».
    pub fn new(frames_per_second: u32) -> Result<Self, WarmUpError> {
        NonZeroU32::new(frames_per_second)
            .map(Self)
            .ok_or(WarmUpError::ZeroFrameRate)
    }

    /// Кадров в секунду.
    pub fn frames_per_second(self) -> u32 {
        self.0.get()
    }
}

/// Самая длинная память шумодава, в целых кадрах (не меньше одного).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DenoiseMemory(NonZeroU32);

impl DenoiseMemory {
    /// Память по пределу накопления шумодава (он дробный в пресетах): дробный предел округляется ВВЕРХ, иначе
    /// разгон кончился бы на кадр раньше, чем память набралась.
    pub fn from_limit_frames(limit_frames: f32) -> Result<Self, WarmUpError> {
        // `u32::MAX as f32` округляется вверх до 2^32, поэтому верхняя граница строгая: `<`, не `<=`.
        let fits = limit_frames.is_finite() && limit_frames >= 1.0 && limit_frames < u32::MAX as f32;
        let rounded_up = limit_frames.ceil() as u32;
        match NonZeroU32::new(rounded_up) {
            Some(frames) if fits => Ok(Self(frames)),
            _ => Err(WarmUpError::InvalidMemoryLimit {
                frames: limit_frames,
                max: u32::MAX,
            }),
        }
    }

    /// Память в кадрах.
    pub fn frames(self) -> u32 {
        self.0.get()
    }
}

/// Правило разгона из конфига приложения (`raw_scene.warm_up`): минимум и запас сверх памяти шумодава.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarmUpRule {
    min_ms: NonZeroU32,
    denoise_margin_frames: u32,
}

impl WarmUpRule {
    /// Правило из конфига. Минимум 0 — ошибка; запас 0 допустим (разгон ровно на память шумодава).
    pub fn new(min_ms: u32, denoise_margin_frames: u32) -> Result<Self, WarmUpError> {
        let min_ms = NonZeroU32::new(min_ms).ok_or(WarmUpError::ZeroMinimum)?;
        Ok(Self {
            min_ms,
            denoise_margin_frames,
        })
    }

    /// Минимальная длина разгона, мс.
    pub fn min_ms(self) -> u32 {
        self.min_ms.get()
    }

    /// Запас сверх памяти шумодава, кадры.
    pub fn denoise_margin_frames(self) -> u32 {
        self.denoise_margin_frames
    }
}

/// Чем определена длина разгона.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WarmUpReason {
    /// Памяти шумодава с запасом хватает в минимум (или ровно в него): длина равна минимуму.
    Minimum,
    /// Память шумодава с запасом длиннее минимума: разгон растянут до `frames` кадров (память + запас).
    DenoiseMemory { frames: u32 },
}

impl WarmUpReason {
    /// Стабильное машинное имя причины для журнала.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimum => "minimum",
            Self::DenoiseMemory { .. } => "denoise_memory",
        }
    }
}

/// Вычисленный разгон сцены вместе со входами, по которым он получен (чтобы порт на ПК видел, почему он такой).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WarmUpPlan {
    duration_ms: u32,
    reason: WarmUpReason,
    rule: WarmUpRule,
    frame_rate: SceneFrameRate,
    denoise_memory: DenoiseMemory,
}

impl WarmUpPlan {
    /// Считает разгон по правилу для данной частоты кадров и самой длинной памяти шумодава.
    ///
    /// Длительность памяти округляется вверх до миллисекунды (сетка рекордера): разгон не бывает короче памяти.
    pub fn compute(
        rule: WarmUpRule,
        frame_rate: SceneFrameRate,
        denoise_memory: DenoiseMemory,
    ) -> Result<Self, WarmUpError> {
        let frames = u64::from(denoise_memory.frames()) + u64::from(rule.denoise_margin_frames());
        let frames_per_second = frame_rate.frames_per_second();
        // frames × 1000 / fps, с округлением вверх: целочисленно, без дробных секунд.
        let memory_ms = (frames * MILLIS_PER_SECOND).div_ceil(u64::from(frames_per_second));
        let memory_ms = u32::try_from(memory_ms).map_err(|_| WarmUpError::TooLong {
            frames,
            frames_per_second,
        })?;
        // Ровно равные длины — «минимум»: растягивать нечем, причина — правило.
        let (duration_ms, reason) = if memory_ms > rule.min_ms() {
            // Кадры в причину пишем тем же числом, что в журнале и в отчётах: u32 (память + запас).
            let frames = u32::try_from(frames).map_err(|_| WarmUpError::TooLong {
                frames,
                frames_per_second,
            })?;
            (memory_ms, WarmUpReason::DenoiseMemory { frames })
        } else {
            (rule.min_ms(), WarmUpReason::Minimum)
        };
        Ok(Self {
            duration_ms,
            reason,
            rule,
            frame_rate,
            denoise_memory,
        })
    }

    /// Длина разгона, мс (то, что вписывается в `warm_up_ms` рекордера сцены).
    pub fn duration_ms(&self) -> u32 {
        self.duration_ms
    }

    /// Длина разгона (на той же миллисекундной сетке, что и в рекордере: экран и журнал показывают одно число).
    pub fn duration(&self) -> Duration {
        Duration::from_millis(u64::from(self.duration_ms))
    }

    /// Чем определена длина.
    pub fn reason(&self) -> WarmUpReason {
        self.reason
    }

    /// Правило, по которому считали.
    pub fn rule(&self) -> WarmUpRule {
        self.rule
    }

    /// Частота кадров сцены на старте.
    pub fn frame_rate(&self) -> SceneFrameRate {
        self.frame_rate
    }

    /// Самая длинная память шумодава.
    pub fn denoise_memory(&self) -> DenoiseMemory {
        self.denoise_memory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(min_ms: u32, margin: u32) -> WarmUpRule {
        WarmUpRule::new(min_ms, margin).expect("правило допустимо")
    }

    fn plan(rule: WarmUpRule, frames_per_second: u32, memory_limit: f32) -> WarmUpPlan {
        WarmUpPlan::compute(
            rule,
            SceneFrameRate::new(frames_per_second).expect("частота допустима"),
            DenoiseMemory::from_limit_frames(memory_limit).expect("память допустима"),
        )
        .expect("план считается")
    }

    /// Таблица владельца: правило по умолчанию (минимум 1 с, запас 4 кадра), частоты × пределы шумодава.
    #[test]
    fn default_rule_over_frame_rates_and_denoise_limits() {
        use WarmUpReason::{DenoiseMemory, Minimum};
        // (к/с, предел, ожидаемые мс, причина)
        let table = [
            (24, 12.0, 1_000, Minimum),                      // 16 кадров = 667 мс
            (24, 16.0, 1_000, Minimum),                      // 20 кадров = 833 мс
            (24, 24.0, 1_167, DenoiseMemory { frames: 28 }), // 28 кадров = 1166,67 мс, вверх до 1167
            (25, 12.0, 1_000, Minimum),                      // 640 мс
            (25, 16.0, 1_000, Minimum),                      // 800 мс
            (25, 24.0, 1_120, DenoiseMemory { frames: 28 }), // ровно 1120 мс
            (30, 12.0, 1_000, Minimum),                      // 533 мс
            (30, 16.0, 1_000, Minimum),                      // 667 мс
            (30, 24.0, 1_000, Minimum),                      // 933 мс
            (50, 12.0, 1_000, Minimum),
            (50, 16.0, 1_000, Minimum),
            (50, 24.0, 1_000, Minimum), // 560 мс
            (60, 12.0, 1_000, Minimum),
            (60, 16.0, 1_000, Minimum),
            (60, 24.0, 1_000, Minimum), // 467 мс
        ];
        for (fps, limit, expected_ms, expected_reason) in table {
            let plan = plan(rule(1_000, 4), fps, limit);
            assert_eq!(plan.duration_ms(), expected_ms, "{fps} к/с, предел {limit}");
            assert_eq!(plan.reason(), expected_reason, "{fps} к/с, предел {limit}");
            assert_eq!(plan.duration(), Duration::from_millis(u64::from(expected_ms)));
        }
    }

    #[test]
    fn a_fractional_limit_is_rounded_up_to_whole_frames() {
        // 12,2 кадра → 13 памяти + 0 запаса = 13 кадров; на 10 к/с это 1300 мс (> минимума 1000).
        let plan = plan(rule(1_000, 0), 10, 12.2);
        assert_eq!(plan.denoise_memory().frames(), 13);
        assert_eq!(plan.duration_ms(), 1_300);
        assert_eq!(plan.reason(), WarmUpReason::DenoiseMemory { frames: 13 });
        // Целый предел остаётся собой.
        assert_eq!(DenoiseMemory::from_limit_frames(24.0).expect("целый").frames(), 24);
    }

    #[test]
    fn the_longest_memory_of_the_three_strengths_wins() {
        let memories =
            [12.0_f32, 16.0, 24.0].map(|limit| DenoiseMemory::from_limit_frames(limit).expect("память допустима"));
        let longest = memories.into_iter().max().expect("три силы");
        assert_eq!(longest.frames(), 24);
    }

    #[test]
    fn zero_margin_covers_exactly_the_memory_and_a_tie_keeps_the_minimum() {
        // 20 кадров на 20 к/с = ровно 1000 мс = минимум: растягивать нечего, причина — минимум.
        let tie = plan(rule(1_000, 0), 20, 20.0);
        assert_eq!(tie.duration_ms(), 1_000);
        assert_eq!(tie.reason(), WarmUpReason::Minimum);
        // 24 кадра на 20 к/с = 1200 мс > минимума: растягиваем, запаса нет, кадров ровно память.
        let longer = plan(rule(1_000, 0), 20, 24.0);
        assert_eq!(longer.duration_ms(), 1_200);
        assert_eq!(longer.reason(), WarmUpReason::DenoiseMemory { frames: 24 });
    }

    #[test]
    fn a_bigger_minimum_wins_over_the_memory() {
        let plan = plan(rule(3_000, 4), 24, 24.0);
        assert_eq!(plan.duration_ms(), 3_000);
        assert_eq!(plan.reason(), WarmUpReason::Minimum);
    }

    #[test]
    fn the_plan_keeps_the_inputs_it_was_made_from() {
        let plan = plan(rule(1_000, 4), 24, 24.0);
        assert_eq!(plan.rule().min_ms(), 1_000);
        assert_eq!(plan.rule().denoise_margin_frames(), 4);
        assert_eq!(plan.frame_rate().frames_per_second(), 24);
        assert_eq!(plan.denoise_memory().frames(), 24);
        assert_eq!(plan.reason().as_str(), "denoise_memory");
        assert_eq!(WarmUpReason::Minimum.as_str(), "minimum");
    }

    #[test]
    fn zero_inputs_are_errors_not_quiet_values() {
        assert_eq!(WarmUpRule::new(0, 4), Err(WarmUpError::ZeroMinimum));
        assert_eq!(SceneFrameRate::new(0), Err(WarmUpError::ZeroFrameRate));
        for bad in [0.0_f32, 0.5, -3.0, f32::NAN, f32::INFINITY, 4.3e9, f32::MAX] {
            assert!(
                matches!(
                    DenoiseMemory::from_limit_frames(bad),
                    Err(WarmUpError::InvalidMemoryLimit { .. })
                ),
                "предел {bad} должен отвергаться"
            );
        }
    }

    #[test]
    fn a_plan_too_long_for_recorder_milliseconds_is_an_error() {
        // 4 млрд кадров на 1 к/с — миллионы часов: в `u32` миллисекунд не влезает.
        let result = WarmUpPlan::compute(
            rule(1_000, 0),
            SceneFrameRate::new(1).expect("1 к/с"),
            DenoiseMemory::from_limit_frames(4_000_000_000.0).expect("помещается в u32"),
        );
        assert!(matches!(result, Err(WarmUpError::TooLong { .. })), "{result:?}");
    }
}
