//! Бюджеты задержки `look-ahead` по режимам стабилизации и их перевод в кадры.
//!
//! # Что такое бюджет
//! Симметричное окно сглаживания ([`crate::trajectory_filter`]) смотрит на одинаковое время в прошлое и в
//! будущее. Чтобы знать будущее на `W` секунд, кадр выдаётся (показывается и пишется в файл) на `W` позже.
//! Это `W` и есть **бюджет задержки** режима: чем он больше, тем сильнее гасится качка от шага (`~2 Гц`),
//! и тем заметнее отстаёт видоискатель.
//!
//! # Единицы и владение
//! Бюджет задаётся **временем**, а не числом кадров: одинаковая частотная характеристика на `24…60 к/с`.
//! В кадры его переводит только [`StabilizationLatencyBudgets::look_ahead_frames`] — одно и то же число
//! обязано уйти и в пул кадров `RawFrameStream`, и в очередь стабилизатора.
//!
//! Значения по умолчанию — решение владельца 09.12.2026; итог выбирается на телефоне сравнением A/B,
//! поэтому бюджеты приходят из конфигурации запуска и здесь только проверяются.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use video_contract::{StabilizationMode, VideoFps};

/// Бюджет задержки режима `Standard` по умолчанию: `4` кадра при `60 к/с` (`≈ 67 мс`).
pub const STANDARD_LOOK_AHEAD_BUDGET: Duration = Duration::from_nanos(66_666_667);

/// Бюджет задержки режимов `Action` и `Horizon` по умолчанию: `8` кадров при `60 к/с` (`≈ 133 мс`).
pub const ACTION_LOOK_AHEAD_BUDGET: Duration = Duration::from_nanos(133_333_333);

/// Наименьший допустимый бюджет: один кадр при `60 к/с`. Меньше — будущего нет вовсе, и симметричному
/// окну не из чего сглаживать (для «без сглаживания» есть режим `Off`).
pub const MIN_LOOK_AHEAD_BUDGET: Duration = Duration::from_nanos(16_666_667);

/// Жёсткий потолок бюджета: `200 мс` — [`MAX_LOOK_AHEAD_FRAMES`] кадров при `60 к/с`. Дальше задержка
/// видоискателя мешает кадрировать, а пул RAW-кадров перестаёт помещаться в память и тепловой запас.
pub const MAX_LOOK_AHEAD_BUDGET: Duration = Duration::from_millis(200);

/// Потолок глубины `look-ahead` в кадрах: [`MAX_LOOK_AHEAD_BUDGET`] при `60 к/с`.
///
/// Столько кадров обязан уметь удержать пул `RawFrameStream` и очередь стабилизатора в потоке рендера.
/// На `120 к/с` бюджет `200 мс` дал бы `24` кадра — глубина режется до потолка, а задержка по времени
/// становится короче бюджета.
pub const MAX_LOOK_AHEAD_FRAMES: usize = 12;

/// Число наносекунд в секунде (для целочисленного перевода бюджета в кадры).
const NANOS_PER_SECOND: u128 = 1_000_000_000;

/// Какой из двух бюджетов имеется в виду (для сообщений об ошибках и имён полей конфигурации).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LatencyBudgetSlot {
    /// Бюджет режима `Standard`.
    Standard,
    /// Общий бюджет режимов `Action` и `Horizon`.
    ActionAndHorizon,
}

impl fmt::Display for LatencyBudgetSlot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Standard => "Standard",
            Self::ActionAndHorizon => "Action/Horizon",
        })
    }
}

/// Почему бюджеты задержки не приняты.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum LatencyBudgetError {
    /// Бюджет вне допустимых пределов.
    #[error(
        "бюджет задержки режима {slot} ({budget:?}) должен быть в {:?}..={:?}",
        MIN_LOOK_AHEAD_BUDGET,
        MAX_LOOK_AHEAD_BUDGET
    )]
    OutOfRange {
        /// Какой бюджет не прошёл проверку.
        slot: LatencyBudgetSlot,
        /// Заданное значение.
        budget: Duration,
    },
}

/// Открытая форма бюджетов для сборки и десериализации [`StabilizationLatencyBudgets`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StabilizationLatencyBudgetsSpec {
    /// Бюджет режима `Standard`.
    pub standard: Duration,
    /// Общий бюджет режимов `Action` и `Horizon`.
    pub action_and_horizon: Duration,
}

impl Default for StabilizationLatencyBudgetsSpec {
    fn default() -> Self {
        Self {
            standard: STANDARD_LOOK_AHEAD_BUDGET,
            action_and_horizon: ACTION_LOOK_AHEAD_BUDGET,
        }
    }
}

/// Проверенные бюджеты задержки `look-ahead` по режимам.
///
/// Инвариант: оба бюджета лежат в [`MIN_LOOK_AHEAD_BUDGET`]`..=`[`MAX_LOOK_AHEAD_BUDGET`]. Поля закрыты,
/// значение создаётся только через [`Self::new`] или [`Self::DEFAULT`], поэтому планировщик и пул кадров
/// не перепроверяют пределы.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(
    try_from = "StabilizationLatencyBudgetsSpec",
    into = "StabilizationLatencyBudgetsSpec"
)]
pub struct StabilizationLatencyBudgets {
    standard: Duration,
    action_and_horizon: Duration,
}

impl StabilizationLatencyBudgets {
    /// Бюджеты по умолчанию: `Standard ≈ 67 мс`, `Action` / `Horizon ≈ 133 мс`.
    pub const DEFAULT: Self = Self {
        standard: STANDARD_LOOK_AHEAD_BUDGET,
        action_and_horizon: ACTION_LOOK_AHEAD_BUDGET,
    };

    /// Проверяет пределы обоих бюджетов и создаёт значение.
    pub fn new(spec: StabilizationLatencyBudgetsSpec) -> Result<Self, LatencyBudgetError> {
        check_budget(LatencyBudgetSlot::Standard, spec.standard)?;
        check_budget(LatencyBudgetSlot::ActionAndHorizon, spec.action_and_horizon)?;
        Ok(Self {
            standard: spec.standard,
            action_and_horizon: spec.action_and_horizon,
        })
    }

    /// Бюджет режима `Standard`.
    #[must_use]
    pub const fn standard(self) -> Duration {
        self.standard
    }

    /// Общий бюджет режимов `Action` и `Horizon`.
    #[must_use]
    pub const fn action_and_horizon(self) -> Duration {
        self.action_and_horizon
    }

    /// Бюджет задержки для режима: на столько кадр выдаётся позже ради симметричного окна (`0` при `Off`).
    #[must_use]
    pub const fn for_mode(self, mode: StabilizationMode) -> Duration {
        match mode {
            StabilizationMode::Off => Duration::ZERO,
            StabilizationMode::Standard => self.standard,
            StabilizationMode::Action | StabilizationMode::Horizon => self.action_and_horizon,
        }
    }

    /// Глубина `look-ahead` в кадрах для режима и номинальной частоты съёмки: ближайшее целое к
    /// `бюджет × частота`, не меньше одного кадра и не больше [`MAX_LOOK_AHEAD_FRAMES`]; при `Off` — `0`.
    ///
    /// Бюджеты по умолчанию:
    ///
    /// | режим | 24 | 30 | 50 | 60 | 120 |
    /// |---|---|---|---|---|---|
    /// | `Standard` (`67 мс`) | 2 | 2 | 3 | 4 | 8 |
    /// | `Action` / `Horizon` (`133 мс`) | 3 | 4 | 7 | 8 | 12 |
    ///
    /// Счёт целочисленный (в наносекундах), чтобы функция была `const` и не зависела от округления `f64`.
    /// Ровно половина кадра округляется вверх: пул кадров никогда не окажется короче очереди планировщика.
    ///
    /// Частоты вне [`VideoFps`] (например, `25 к/с`) отдельной строки не требуют: планировщик сам отпускает
    /// кадр по времени, а не по счёту (см. [`crate::trajectory::LookAheadPlanner`]).
    #[must_use]
    pub const fn look_ahead_frames(self, mode: StabilizationMode, fps: VideoFps) -> usize {
        let budget_ns = self.for_mode(mode).as_nanos();
        if budget_ns == 0 {
            return 0;
        }
        let rounded_frames = (budget_ns * fps.as_u32() as u128 + NANOS_PER_SECOND / 2) / NANOS_PER_SECOND;
        if rounded_frames < 1 {
            1
        } else if rounded_frames > MAX_LOOK_AHEAD_FRAMES as u128 {
            MAX_LOOK_AHEAD_FRAMES
        } else {
            // Значение лежит в `1..=MAX_LOOK_AHEAD_FRAMES`, приведение к `usize` без потерь.
            rounded_frames as usize
        }
    }

    /// Открытая форма (для отчётов и сериализации).
    #[must_use]
    pub const fn spec(self) -> StabilizationLatencyBudgetsSpec {
        StabilizationLatencyBudgetsSpec {
            standard: self.standard,
            action_and_horizon: self.action_and_horizon,
        }
    }
}

impl Default for StabilizationLatencyBudgets {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<StabilizationLatencyBudgetsSpec> for StabilizationLatencyBudgets {
    type Error = LatencyBudgetError;

    fn try_from(spec: StabilizationLatencyBudgetsSpec) -> Result<Self, Self::Error> {
        Self::new(spec)
    }
}

impl From<StabilizationLatencyBudgets> for StabilizationLatencyBudgetsSpec {
    fn from(budgets: StabilizationLatencyBudgets) -> Self {
        budgets.spec()
    }
}

/// Глубина `look-ahead` в кадрах для режима и номинальной частоты съёмки при заданных бюджетах задержки.
///
/// Именованная обёртка над [`StabilizationLatencyBudgets::look_ahead_frames`] для мест вызова, где важно
/// видеть все три входа сразу: режим, частоту и бюджеты (они приходят из конфигурации запуска).
#[must_use]
pub const fn look_ahead_frames(mode: StabilizationMode, fps: VideoFps, budgets: StabilizationLatencyBudgets) -> usize {
    budgets.look_ahead_frames(mode, fps)
}

/// Очередь `look-ahead` одного потока: потолок в кадрах и бюджет времени.
///
/// Кадр отпускается, когда набрано **любое** из двух: пул кадров больше держать не может (`max_frames`)
/// или будущего уже накоплено на бюджет (`time_budget`). На номинальной частоте оба условия совпадают,
/// если `max_frames` посчитан через [`StabilizationLatencyBudgets::look_ahead_frames`]; при просадке
/// частоты кадров срабатывает потолок, при её росте — бюджет.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookAheadWindow {
    /// Сколько кадров будущего разрешено держать (жёсткий потолок от пула кадров).
    pub max_frames: usize,
    /// Сколько времени будущего нужно фильтру; он же задаёт ширину окна сглаживания.
    pub time_budget: Duration,
}

impl LookAheadWindow {
    /// Очередь без будущего: кадр выдаётся сразу и без сглаживания.
    pub const IMMEDIATE: Self = Self {
        max_frames: 0,
        time_budget: Duration::ZERO,
    };
}

/// Проверяет один бюджет против пределов.
fn check_budget(slot: LatencyBudgetSlot, budget: Duration) -> Result<(), LatencyBudgetError> {
    if budget < MIN_LOOK_AHEAD_BUDGET || budget > MAX_LOOK_AHEAD_BUDGET {
        return Err(LatencyBudgetError::OutOfRange { slot, budget });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn budgets(standard_ms: u64, action_ms: u64) -> StabilizationLatencyBudgets {
        StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
            standard: Duration::from_millis(standard_ms),
            action_and_horizon: Duration::from_millis(action_ms),
        })
        .expect("бюджеты в пределах")
    }

    #[test]
    fn default_depth_follows_time_budget_at_every_frame_rate() {
        let expected = [
            (VideoFps::Fps24, 2, 3),
            (VideoFps::Fps30, 2, 4),
            (VideoFps::Fps50, 3, 7),
            (VideoFps::Fps60, 4, 8),
            // На 120 к/с бюджет Action дал бы 16 кадров — потолок 12.
            (VideoFps::Fps120, 8, 12),
        ];
        let defaults = StabilizationLatencyBudgets::default();
        for (fps, standard, action) in expected {
            assert_eq!(
                defaults.look_ahead_frames(StabilizationMode::Off, fps),
                0,
                "{fps:?}: Off"
            );
            assert_eq!(
                defaults.look_ahead_frames(StabilizationMode::Standard, fps),
                standard,
                "{fps:?}: Standard"
            );
            assert_eq!(
                defaults.look_ahead_frames(StabilizationMode::Action, fps),
                action,
                "{fps:?}: Action"
            );
            assert_eq!(
                defaults.look_ahead_frames(StabilizationMode::Horizon, fps),
                action,
                "{fps:?}: Horizon"
            );
        }
    }

    #[test]
    fn chosen_budgets_change_the_depth_per_mode_and_stay_under_the_ceiling() {
        // Сравнение A/B на телефоне: Standard 100 мс, Action/Horizon 200 мс.
        let tuned = budgets(100, 200);
        assert_eq!(tuned.for_mode(StabilizationMode::Standard), Duration::from_millis(100));
        assert_eq!(tuned.for_mode(StabilizationMode::Horizon), Duration::from_millis(200));
        assert_eq!(tuned.for_mode(StabilizationMode::Off), Duration::ZERO);
        for (fps, standard, action) in [
            (VideoFps::Fps24, 2, 5),
            (VideoFps::Fps30, 3, 6),
            (VideoFps::Fps50, 5, 10),
            (VideoFps::Fps60, 6, 12),
            (VideoFps::Fps120, 12, 12),
        ] {
            assert_eq!(
                tuned.look_ahead_frames(StabilizationMode::Standard, fps),
                standard,
                "{fps:?}"
            );
            assert_eq!(
                tuned.look_ahead_frames(StabilizationMode::Action, fps),
                action,
                "{fps:?}"
            );
            assert_eq!(
                tuned.look_ahead_frames(StabilizationMode::Horizon, fps),
                action,
                "{fps:?}"
            );
        }
        // Режимы независимы: бюджет Standard не трогает глубину Action, и наоборот.
        let only_standard = budgets(133, 133);
        assert_eq!(
            only_standard.look_ahead_frames(StabilizationMode::Standard, VideoFps::Fps60),
            8
        );
    }

    #[test]
    fn ceiling_in_frames_is_the_ceiling_budget_at_sixty_frames_per_second() {
        let widest = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
            standard: MAX_LOOK_AHEAD_BUDGET,
            action_and_horizon: MAX_LOOK_AHEAD_BUDGET,
        })
        .expect("потолок допустим");
        assert_eq!(
            widest.look_ahead_frames(StabilizationMode::Standard, VideoFps::Fps60),
            MAX_LOOK_AHEAD_FRAMES
        );
        // Наименьший бюджет — ровно один кадр при 60 к/с, а на 24 к/с глубина не падает до нуля.
        let narrowest = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
            standard: MIN_LOOK_AHEAD_BUDGET,
            action_and_horizon: MIN_LOOK_AHEAD_BUDGET,
        })
        .expect("нижний предел допустим");
        assert_eq!(
            narrowest.look_ahead_frames(StabilizationMode::Action, VideoFps::Fps60),
            1
        );
        assert_eq!(
            narrowest.look_ahead_frames(StabilizationMode::Action, VideoFps::Fps24),
            1
        );
    }

    #[test]
    fn budgets_outside_the_limits_are_rejected_with_the_offending_slot() {
        let too_long = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
            action_and_horizon: Duration::from_millis(201),
            ..StabilizationLatencyBudgetsSpec::default()
        });
        assert_eq!(
            too_long,
            Err(LatencyBudgetError::OutOfRange {
                slot: LatencyBudgetSlot::ActionAndHorizon,
                budget: Duration::from_millis(201),
            })
        );
        let too_short = StabilizationLatencyBudgets::new(StabilizationLatencyBudgetsSpec {
            standard: Duration::from_millis(5),
            ..StabilizationLatencyBudgetsSpec::default()
        });
        assert_eq!(
            too_short,
            Err(LatencyBudgetError::OutOfRange {
                slot: LatencyBudgetSlot::Standard,
                budget: Duration::from_millis(5),
            })
        );
        let message = too_short.expect_err("ошибка").to_string();
        assert!(message.contains("Standard"), "{message}");
    }

    #[test]
    fn serialized_budgets_are_validated_on_the_way_back() {
        let tuned = budgets(100, 200);
        let json = serde_json::to_string(&tuned).expect("сериализация");
        let restored: StabilizationLatencyBudgets = serde_json::from_str(&json).expect("разбор");
        assert_eq!(restored, tuned);
        // Значение за потолком не проходит и через десериализацию.
        let over = json.replace("\"secs\":0,\"nanos\":200000000", "\"secs\":1,\"nanos\":0");
        assert_ne!(over, json, "строка с бюджетом Action найдена");
        assert!(serde_json::from_str::<StabilizationLatencyBudgets>(&over).is_err());
    }
}
