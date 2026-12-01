//! Экспозиция кадра и единицы памяти временного слоя: чтобы смена выдержки, ISO, баланса белого
//! или виньетирования не выглядела движением (инвариант 3).
//!
//! # Единицы памяти
//! Сенсор линеен до насыщения: при той же сцене нормированный сигнал `(raw − чёрный) / (белый − чёрный)`
//! пропорционален «выдержка × ISO» (`ExposureProduct`). Плоскость шва — этот сигнал, умноженный на
//! усиление отсчёта `g = виньетирование × баланс` ТОГО кадра. Память хранится в линейных единицах
//! сенсора при ОПОРНОЙ экспозиции (кадр начала памяти, её держит [`crate::ledger::MemoryLedger`]):
//! ```text
//! память m = плоскость / (g · r)          r = текущая экспозиция / опорная
//! история в единицах текущей плоскости = m · g_текущего · r
//! ```
//! Так баланс белого (меняется от кадра к кадру: нейтраль телефона, слежение «Auto»), карта
//! виньетирования и экспозиция в память не попадают, и проверка по шуму не принимает их смену за
//! движение. `g` берётся у отсчёта ЦЕЛИ текущего кадра: виньетирование — свойство места на сенсоре.

use std::time::Duration;

use camera_contract::auto_exposure::ExposureProduct;
use noise_model::AppliedGain;

/// Экспозиция кадра.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FrameExposure {
    /// Выдержка × ISO из результата кадра.
    Known(ExposureProduct),
    /// HAL не отдал честной выдержки или ISO (ноль): пересчитать память нечем.
    Unreported,
}

impl FrameExposure {
    /// Экспозиция из результата кадра; ноль в выдержке или ISO — [`Self::Unreported`], а не подстановка.
    pub fn from_result(exposure_time: Duration, sensitivity_iso: u32) -> Self {
        match ExposureProduct::from_result(exposure_time, sensitivity_iso) {
            Some(product) => Self::Known(product),
            None => Self::Unreported,
        }
    }
}

/// Множитель `r = текущая экспозиция / опорная`: во сколько раз сигнал текущего кадра больше,
/// чем был бы при опорной экспозиции. Инвариант: конечный и больше нуля.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct ExposureRatio(f64);

impl ExposureRatio {
    /// Экспозиция не менялась.
    pub const UNITY: Self = Self(1.0);

    /// Множитель между текущей и опорной экспозицией. `None` — частное вышло за конечные числа
    /// (у `ExposureProduct` оба значения конечны и положительны, так что только при переполнении).
    pub fn between(current: ExposureProduct, reference: ExposureProduct) -> Option<Self> {
        let ratio = current.seconds_iso() / reference.seconds_iso();
        (ratio.is_finite() && ratio > 0.0).then_some(Self(ratio))
    }

    pub const fn value(self) -> f64 {
        self.0
    }

    /// Значение памяти (линейные единицы при опорной экспозиции) в единицах плоскости текущего
    /// кадра для отсчёта с усилением `gain`: `m · g · r`.
    pub fn memory_to_plane(self, memory_value: f32, gain: AppliedGain) -> f32 {
        (f64::from(memory_value) * gain.value() * self.0) as f32
    }

    /// Значение плоскости текущего кадра в единицах памяти: `плоскость / (g · r)`.
    pub fn plane_to_memory(self, plane_value: f32, gain: AppliedGain) -> f32 {
        (f64::from(plane_value) / (gain.value() * self.0)) as f32
    }

    /// Линейный сигнал памяти при ТЕКУЩЕЙ экспозиции (`m · r`) — для проверки насыщения.
    pub fn memory_to_current_linear(self, memory_value: f32) -> f64 {
        f64::from(memory_value) * self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn product(seconds: f64, iso: u32) -> ExposureProduct {
        ExposureProduct::from_result(Duration::from_secs_f64(seconds), iso).unwrap()
    }

    #[test]
    fn ratio_counts_both_exposure_time_and_sensitivity() {
        // 20 мс, ISO 800 против 10 мс, ISO 400: света в 4 раза больше.
        let ratio = ExposureRatio::between(product(0.02, 800), product(0.01, 400)).unwrap();
        assert!((ratio.value() - 4.0).abs() < 1e-9, "{ratio:?}");
        let gain = AppliedGain::new(2.5).unwrap();
        // Память 0,1 → плоскость текущего кадра 0,1 · 2,5 · 4 = 1,0 и обратно.
        assert!((ratio.memory_to_plane(0.1, gain) - 1.0).abs() < 1e-7);
        assert!((ratio.plane_to_memory(1.0, gain) - 0.1).abs() < 1e-7);
        assert!((ratio.memory_to_current_linear(0.1) - 0.4).abs() < 1e-7);
        // Отрицательный сигнал под чёрным пересчитывается тем же множителем, знак сохраняется.
        assert!(ratio.memory_to_plane(-0.01, gain) < 0.0);
    }

    #[test]
    fn zero_exposure_or_iso_is_unreported_not_substituted() {
        assert_eq!(
            FrameExposure::from_result(Duration::ZERO, 100),
            FrameExposure::Unreported
        );
        assert_eq!(
            FrameExposure::from_result(Duration::from_millis(10), 0),
            FrameExposure::Unreported
        );
        assert!(matches!(
            FrameExposure::from_result(Duration::from_millis(10), 100),
            FrameExposure::Known(_)
        ));
    }
}
