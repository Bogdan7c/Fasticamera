//! Форма симметричного окна сглаживания траектории и бюджет задержки `look-ahead`.
//!
//! # Зачем окно симметричное
//! Сглаженная поза кадра в момент `t₀` — взвешенное среднее сырых поз из окна `[t₀ − H, t₀ + H]`
//! с весами `K((t − t₀) / H)`, одинаковыми для прошлого и будущего. У такого фильтра **нулевая фаза**:
//! равномерная проводка (поза линейна по времени) воспроизводится без отставания, а после остановки
//! руки картинка замирает ровно через `H` — длинного «резинового» хвоста старого асимметричного окна
//! (прошлое до 500 мс против будущего 50 мс) больше нет.
//!
//! Цена симметрии — задержка показа и записи: чтобы знать будущее на `W` секунд, кадр выдаётся на `W`
//! позже. Эта задержка и есть бюджет режима ([`crate::latency_budget::StabilizationLatencyBudgets`]):
//! он приходит из конфигурации запуска, ширина окна следует за ним.
//!
//! # Единицы
//! Всё в этом модуле выражено во времени (секунды), а не в кадрах: одна и та же частотная характеристика
//! получается на 24, 25, 30, 50 и 60 к/с. В кадры бюджет пересчитывает только [`crate::look_ahead_frames`] —
//! для пула кадров и очереди `look-ahead`, которые считают ёмкость в штуках.

use video_contract::{PanResponseCurve, StabilizationMode, StabilizationSettings};

/// Показатель степени окна при чувствительности `0` в режиме `Standard` (мягкое окно).
const STANDARD_GENTLE_KERNEL_EXPONENT: f64 = 1.0;

/// Показатель степени окна при чувствительности `0` в режимах `Action` / `Horizon`.
const ACTION_GENTLE_KERNEL_EXPONENT: f64 = 2.0;

/// Во сколько раз показатель степени уменьшается от чувствительности `0` к `100`
/// (меньше показатель → окно ближе к прямоугольному → сильнее гасится шаг `2–3 Гц`).
const STRONG_TO_GENTLE_EXPONENT_RATIO: f64 = 0.25;

/// Устойчивая скорость поворота, с которой окно начинает сужаться (`12°/с`).
///
/// Чуть выше 99-го перцентиля устойчивой скорости на реальных записях ходьбы (`9–12°/с` на базе
/// [`PAN_SPEED_BASELINE_S`]), поэтому обычная ходьба окно не сужает, а уже медленная проводка
/// (`17–25°/с` на записи `pan slow`) — сужает.
const PAN_NARROWING_START_RAD_S: f64 = 0.209;

/// Устойчивая скорость поворота, на которой сужение окна достигает предела (`60°/с`).
const PAN_NARROWING_FULL_RAD_S: f64 = 1.047;

/// Наименьшая доля ширины окна при быстрой проводке: на `≥ 60°/с` окно вдвое уже.
const PAN_NARROWING_MIN_FRACTION: f64 = 0.5;

/// База оценки устойчивой скорости поворота, секунды: чистое смещение позы за `0.5 с` — примерно один
/// период шага при ходьбе (`~2 Гц`), поэтому качание шага в оценке взаимно гасится, а проводка остаётся.
pub(crate) const PAN_SPEED_BASELINE_S: f64 = 0.5;

/// Симметричное окно сглаживания одного кадра.
///
/// Вес отсчёта со сдвигом `d` секунд от сглаживаемого кадра:
/// `K(d) = (1 − (d / H)²)^p` при `|d| < H` и `0` вне окна, где `H` — полуширина окна, `p` — показатель.
/// При `p = 1` это параболическое окно Уэлча, при `p → 0` — прямоугольное. На краях `K = 0`, поэтому
/// кадр входит в окно и выходит из него с нулевым весом: плавное изменение `H` (сужение на проводке,
/// разгон окна в начале записи) не даёт скачков сглаженной позы.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TrajectoryKernel {
    half_width_s: f64,
    exponent: f64,
}

impl TrajectoryKernel {
    /// Окно с полушириной `half_width_s` секунд и формой по настройкам режима.
    pub(crate) fn new(half_width_s: f64, settings: StabilizationSettings) -> Self {
        Self {
            half_width_s,
            exponent: kernel_exponent(settings),
        }
    }

    /// Полуширина окна `H`, секунды.
    pub(crate) const fn half_width_s(self) -> f64 {
        self.half_width_s
    }

    /// Вес отсчёта, сдвинутого на `offset_s` секунд от сглаживаемого кадра (знак сдвига не важен).
    pub(crate) fn weight(self, offset_s: f64) -> f64 {
        if self.half_width_s <= 0.0 {
            return 0.0;
        }
        let normalized = offset_s / self.half_width_s;
        let inside = 1.0 - normalized * normalized;
        if inside <= 0.0 {
            return 0.0;
        }
        inside.powf(self.exponent)
    }
}

/// Показатель степени окна `p` по режиму и чувствительности `s ∈ [0, 1]`:
/// `p = p_мягкий · r^s`, где `r` — [`STRONG_TO_GENTLE_EXPONENT_RATIO`].
///
/// `Standard`: `1.0 → 0.5 → 0.25`, `Action` / `Horizon`: `2.0 → 1.0 → 0.5` (чувствительность `0 → 50 → 100`).
/// Узкому окну `Standard` выгоднее форма ближе к прямоугольной, широкому окну `Action` — параболическая:
/// так на реальных записях ходьбы получается наименьшая остаточная «дёрганость» (замеры стенда G2).
fn kernel_exponent(settings: StabilizationSettings) -> f64 {
    let gentle = match settings.mode {
        StabilizationMode::Off | StabilizationMode::Standard => STANDARD_GENTLE_KERNEL_EXPONENT,
        StabilizationMode::Action | StabilizationMode::Horizon => ACTION_GENTLE_KERNEL_EXPONENT,
    };
    let sensitivity = f64::from(settings.sensitivity.value()) / 100.0;
    gentle * STRONG_TO_GENTLE_EXPONENT_RATIO.powf(sensitivity)
}

/// Доля ширины окна (`0.5..=1.0`) по устойчивой скорости поворота и выбранной кривой панорамы.
///
/// `AdaptiveRelease`: до `12°/с` окно полное, дальше плавно (`smoothstep`) сужается и на `60°/с` становится
/// вдвое уже — начало и конец проводки меньше «плывут», картинка быстрее встаёт после остановки.
/// `LockedHold`: окно всегда полное («штатив»).
///
/// Сужение не нужно ради отставания — у симметричного окна его нет при любой ширине; оно уменьшает
/// только размах расхождения «рука ↔ картинка» на разгоне и торможении проводки.
pub(crate) fn pan_narrowing_fraction(sustained_speed_rad_s: f64, pan_response: PanResponseCurve) -> f64 {
    match pan_response {
        PanResponseCurve::LockedHold => 1.0,
        PanResponseCurve::AdaptiveRelease => {
            let position = ((sustained_speed_rad_s - PAN_NARROWING_START_RAD_S)
                / (PAN_NARROWING_FULL_RAD_S - PAN_NARROWING_START_RAD_S))
                .clamp(0.0, 1.0);
            let eased = position * position * (3.0 - 2.0 * position);
            1.0 + (PAN_NARROWING_MIN_FRACTION - 1.0) * eased
        }
    }
}

#[cfg(test)]
mod tests {
    use video_contract::StabilizationSensitivity;

    use super::*;

    fn settings(mode: StabilizationMode, sensitivity: u8) -> StabilizationSettings {
        StabilizationSettings {
            mode,
            sensitivity: StabilizationSensitivity::try_from(sensitivity).expect("sens"),
            pan_response: PanResponseCurve::AdaptiveRelease,
        }
    }

    #[test]
    fn kernel_is_symmetric_zero_at_edges_and_sharper_with_sensitivity() {
        let kernel = TrajectoryKernel::new(0.1, settings(StabilizationMode::Action, 50));
        assert!((kernel.weight(0.0) - 1.0).abs() < 1e-12);
        assert!((kernel.weight(0.04) - kernel.weight(-0.04)).abs() < 1e-12);
        assert_eq!(kernel.weight(0.1), 0.0);
        assert_eq!(kernel.weight(-0.25), 0.0);
        // Action/50 — окно Уэлча: вес на половине полуширины = 1 − 0.25.
        assert!((kernel.weight(0.05) - 0.75).abs() < 1e-12);

        // Выше чувствительность → окно ближе к прямоугольному → вес у края больше.
        let gentle = TrajectoryKernel::new(0.1, settings(StabilizationMode::Action, 0));
        let strong = TrajectoryKernel::new(0.1, settings(StabilizationMode::Action, 100));
        assert!(gentle.weight(0.08) < kernel.weight(0.08));
        assert!(kernel.weight(0.08) < strong.weight(0.08));
    }

    #[test]
    fn narrowing_starts_above_walking_speed_and_never_applies_to_locked_hold() {
        let adaptive = PanResponseCurve::AdaptiveRelease;
        // 10°/с — качание корпуса при ходьбе: окно полное.
        assert_eq!(pan_narrowing_fraction(10.0_f64.to_radians(), adaptive), 1.0);
        // 20°/с — медленная проводка: окно уже начало сужаться (со старым порогом 30°/с было бы 1.0).
        let slow_pan = pan_narrowing_fraction(20.0_f64.to_radians(), adaptive);
        assert!(slow_pan < 0.97 && slow_pan > 0.8, "20°/с: {slow_pan}");
        // 60°/с и выше — предел сужения.
        assert!((pan_narrowing_fraction(60.0_f64.to_radians(), adaptive) - 0.5).abs() < 1e-3);
        assert!((pan_narrowing_fraction(200.0_f64.to_radians(), adaptive) - 0.5).abs() < 1e-12);
        assert_eq!(
            pan_narrowing_fraction(200.0_f64.to_radians(), PanResponseCurve::LockedHold),
            1.0
        );
    }
}
