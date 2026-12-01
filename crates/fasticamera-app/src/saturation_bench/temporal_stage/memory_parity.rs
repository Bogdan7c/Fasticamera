//! Сверка ПАМЯТИ слоя с памятью эталона CPU после каждого кадра паритета на устройстве (план `denoise`, сессия 05,
//! пакет J).
//!
//! # Зачем отдельно от выхода
//! Паритет пошаговый: эталон кадра `k + 1` складывает с памятью GPU после кадра `k`. Поэтому ошибка, которая есть
//! ТОЛЬКО в записи памяти на устройстве (упаковка `f16`, знак счёта = метка насыщения, `m = out / (g·r)`), в выход
//! следующих кадров не попадает: эталон честно складывает с той же испорченной памятью. Увидеть её можно только
//! сравнив записанную память с памятью, которую эталон записал бы сам. Допуски — как в
//! `denoise-vulkan/tests/parity.rs`: значения `f32` — допуск одного кадра, значения `f16` — шаг `f16` вокруг
//! округлённого эталона, счёт кадров — шаг `f16`, метка насыщения — точно.
//!
//! Модуль не знает GPU: ему дают уже раскодированные отсчёты обеих сторон.

use crate::saturation_bench::stage_parity::MemoryMismatches;
use denoise_model::SensorSaturation;
use denoise_vulkan::HistoryPrecision;
use denoise_vulkan::layout::round_to_f16;

/// Допуск `f32`, абсолютная часть (единицы плоскости или памяти): как `f32_tolerance` в
/// `denoise-vulkan/tests/parity.rs`.
const F32_TOLERANCE_ABSOLUTE: f32 = 2e-6;
/// Допуск `f32`, доля значения эталона.
const F32_TOLERANCE_RELATIVE: f32 = 4e-6;
/// Наименьший показатель нормального `f16` (2⁻¹⁴): ниже — денормали с постоянным шагом 2⁻²⁴.
const F16_MIN_EXPONENT: f32 = -14.0;
/// Битов мантиссы `f16`: шаг у значения с показателем `e` — `2^(e − 10)`.
const F16_MANTISSA_BITS: i32 = 10;

/// Отличие GPU от эталона `cpu` в допуске одного кадра `f32` (тот же допуск у выхода и у памяти `f32`).
pub fn within_f32_tolerance(gpu: f32, cpu: f32) -> bool {
    (gpu - cpu).abs() <= F32_TOLERANCE_ABSOLUTE + F32_TOLERANCE_RELATIVE * cpu.abs()
}

/// Шаг сетки `f16` у значения (`2^(e − 10)`, у денормалей `2⁻²⁴`).
fn f16_step(value: f32) -> f32 {
    let exponent = value.abs().max(f32::MIN_POSITIVE).log2().floor().max(F16_MIN_EXPONENT) as i32;
    2f32.powi(exponent - F16_MANTISSA_BITS)
}

/// Отсчёты памяти одной стороны (по индексу плоскости, в одном порядке у обеих сторон).
#[derive(Debug, Clone, Copy)]
pub struct MemorySamples<'a> {
    /// Значения памяти (линейные опорные единицы).
    pub values: &'a [f32],
    /// Счёт кадров (дробный: сила сложения меньше 1 и хранение в `f16`).
    pub counts: &'a [f32],
    /// Метки насыщения.
    pub marks: &'a [SensorSaturation],
}

/// Счёт сверки памяти по кадрам паритета.
#[derive(Debug, Default)]
pub struct MemoryTally {
    pub mismatches: MemoryMismatches,
    /// Первое расхождение словами (кадр, что, отсчёт, GPU, CPU).
    pub first_violation: Option<String>,
}

impl MemoryTally {
    /// Сверка памяти после кадра `frame`: GPU (`gpu`, точность `precision`) против эталона (`cpu`).
    pub fn compare(&mut self, frame: u64, precision: HistoryPrecision, gpu: MemorySamples<'_>, cpu: MemorySamples<'_>) {
        for (index, (gpu_value, cpu_value)) in gpu.values.iter().zip(cpu.values).enumerate() {
            if !value_within_memory_tolerance(precision, *gpu_value, *cpu_value) {
                self.mismatches.values += 1;
                self.note(|| format!("кадр {frame}, значение памяти {index}: GPU {gpu_value:e}, CPU {cpu_value:e}"));
            }
        }
        for (index, (gpu_count, cpu_count)) in gpu.counts.iter().zip(cpu.counts).enumerate() {
            if !count_within_f16_step(*gpu_count, *cpu_count) {
                self.mismatches.counts += 1;
                self.note(|| format!("кадр {frame}, счёт кадров {index}: GPU {gpu_count}, CPU {cpu_count}"));
            }
        }
        for (index, (gpu_mark, cpu_mark)) in gpu.marks.iter().zip(cpu.marks).enumerate() {
            if gpu_mark != cpu_mark {
                self.mismatches.marks += 1;
                self.note(|| format!("кадр {frame}, метка насыщения {index}: GPU {gpu_mark:?}, CPU {cpu_mark:?}"));
            }
        }
    }

    /// Запомнить первое расхождение (текст строится только для первого).
    fn note(&mut self, describe: impl FnOnce() -> String) {
        if self.first_violation.is_none() {
            self.first_violation = Some(describe());
        }
    }
}

/// Значение памяти GPU в допуске своей точности: `f32` — допуск одного кадра, `f16` — шаг `f16` вокруг эталона,
/// округлённого к ближайшему `f16` (GPU может отбросить хвост, а не округлить: шаг покрывает оба). Не-число — нет.
fn value_within_memory_tolerance(precision: HistoryPrecision, gpu: f32, cpu: f32) -> bool {
    if !gpu.is_finite() || !cpu.is_finite() {
        return false;
    }
    match precision {
        HistoryPrecision::F32 => within_f32_tolerance(gpu, cpu),
        HistoryPrecision::F16 => {
            let rounded = round_to_f16(cpu);
            (gpu - rounded).abs() <= f16_step(rounded)
        }
    }
}

/// Счёт кадров GPU (всегда `f16`) не дальше шага `f16` от эталона. Не-число — нет.
fn count_within_f16_step(gpu: f32, cpu: f32) -> bool {
    gpu.is_finite() && cpu.is_finite() && (gpu - cpu).abs() <= f16_step(cpu)
}

#[cfg(test)]
mod tests {
    use super::*;

    use SensorSaturation::{Saturated, Unsaturated};

    /// Память эталона: значение около 0,3 (шаг `f16` там 2⁻¹² ≈ 2,4e-4), дробный счёт, обе метки.
    const CPU_VALUES: [f32; 3] = [0.3, 1.5e-3, 0.0];
    const CPU_COUNTS: [f32; 3] = [3.75, 1.0, 16.0];
    const CPU_MARKS: [SensorSaturation; 3] = [Unsaturated, Saturated, Unsaturated];

    fn cpu() -> MemorySamples<'static> {
        MemorySamples {
            values: &CPU_VALUES,
            counts: &CPU_COUNTS,
            marks: &CPU_MARKS,
        }
    }

    fn tally_of(
        precision: HistoryPrecision,
        values: &[f32],
        counts: &[f32],
        marks: &[SensorSaturation],
    ) -> MemoryTally {
        let mut tally = MemoryTally::default();
        tally.compare(7, precision, MemorySamples { values, counts, marks }, cpu());
        tally
    }

    #[test]
    fn memory_equal_to_the_reference_within_its_precision_is_clean() {
        let f16_values = CPU_VALUES.map(round_to_f16);
        let tally = tally_of(HistoryPrecision::F16, &f16_values, &CPU_COUNTS, &CPU_MARKS);
        assert_eq!(tally.mismatches, MemoryMismatches::default());
        assert_eq!(tally.first_violation, None);
        // Отброшенный хвост вместо округления — в пределах шага: на GPU так пишется `f16` (14o).
        let truncated = [round_to_f16(0.3) - f16_step(0.3), 1.5e-3, 0.0];
        assert_eq!(
            tally_of(HistoryPrecision::F16, &truncated, &CPU_COUNTS, &CPU_MARKS).mismatches,
            MemoryMismatches::default()
        );
        let tally = tally_of(HistoryPrecision::F32, &CPU_VALUES, &CPU_COUNTS, &CPU_MARKS);
        assert_eq!(tally.mismatches.total(), 0);
    }

    #[test]
    fn each_memory_defect_alone_is_counted_in_its_own_column_with_the_first_one_named() {
        // Значение f16 на два шага от эталона (испорченная упаковка f16).
        let two_steps = [round_to_f16(0.3) + 2.0 * f16_step(0.3), 1.5e-3, 0.0];
        let values = tally_of(HistoryPrecision::F16, &two_steps, &CPU_COUNTS, &CPU_MARKS);
        assert_eq!(
            values.mismatches,
            MemoryMismatches {
                values: 1,
                ..MemoryMismatches::default()
            }
        );
        assert!(
            values
                .first_violation
                .as_deref()
                .is_some_and(|text| text.contains("кадр 7, значение памяти 0")),
            "{:?}",
            values.first_violation
        );
        // Значение f32 за допуском одного кадра (m = out / (g·r) посчитано не так).
        let f32_off = [0.3 * (1.0 + 1e-4), 1.5e-3, 0.0];
        assert_eq!(
            tally_of(HistoryPrecision::F32, &f32_off, &CPU_COUNTS, &CPU_MARKS)
                .mismatches
                .values,
            1
        );
        // Не-число в памяти — расхождение при любой точности.
        let nan = [f32::NAN, 1.5e-3, 0.0];
        assert_eq!(
            tally_of(HistoryPrecision::F32, &nan, &CPU_COUNTS, &CPU_MARKS)
                .mismatches
                .values,
            1
        );
        // Счёт на четверть кадра мимо (шаг f16 у 3,75 — 2⁻⁸): дробная часть счёта сверяется, не усекается.
        let counts = tally_of(HistoryPrecision::F32, &CPU_VALUES, &[4.0, 1.0, 16.0], &CPU_MARKS);
        assert_eq!(
            counts.mismatches,
            MemoryMismatches {
                counts: 1,
                ..MemoryMismatches::default()
            }
        );
        // Метка насыщения перевёрнута (знак счёта записан не тот).
        let marks = tally_of(
            HistoryPrecision::F32,
            &CPU_VALUES,
            &CPU_COUNTS,
            &[Unsaturated, Unsaturated, Unsaturated],
        );
        assert_eq!(
            marks.mismatches,
            MemoryMismatches {
                marks: 1,
                ..MemoryMismatches::default()
            }
        );
        assert!(
            marks
                .first_violation
                .is_some_and(|text| text.contains("метка насыщения 1"))
        );
    }
}
