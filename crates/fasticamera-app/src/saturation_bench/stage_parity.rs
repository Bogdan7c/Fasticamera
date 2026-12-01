//! Паритет стадии-кандидата НА УСТРОЙСТВЕ (план `denoise`, сессия 05, пакет G2): что просит исполнитель у фабрики
//! стадий ([`StageParityRequest`]) и что получает назад ([`StageParityOutcome`]).
//!
//! # Зачем на телефоне
//! «Бит-в-бит на ПК на Adreno ничего не гарантирует» (инвариант 7, 16a): компилятор устройства иначе склеивает fma.
//! Строка кандидата поэтому несёт свой паритет: после прогона строки стадия того же рецепта на ТОМ ЖЕ устройстве
//! гонит K кадров той же серии, и каждый кадр сверяется с эталоном CPU пошагово (эталон кадра `k` складывает вход
//! кадра с памятью GPU после кадра `k − 1` — допуск одного кадра, как в `denoise-vulkan/tests/parity.rs`).
//!
//! # Компактная строка результата
//! `имя|max_abs|сверх_допуска|не_числа|сложено/кадров|вердикт` (сверх допуска — отсчёты выхода плюс расхождения
//! памяти: значения, счёт кадров, метки насыщения) ([`StageParityOutcome::compact_row`]; её читает
//! `scripts/smoke_checks_saturation.py`). Провал или «не измерено» делает вердикт строки таблицы `stage_parity`.

use camera_contract::geometry::PixelSize;
use gpu_vulkan::context::GpuContext;
use isp_model::params::IspParams;
use isp_vulkan::saturation::SequenceConfig;
use serde::Serialize;

use super::parity_report::{VERDICT_FAIL, VERDICT_PASS, VERDICT_UNAVAILABLE};

/// Ячейка компактной строки, когда числа нет.
const NO_NUMBER_CELL: &str = "-";

/// Что нужно фабрике, чтобы померить паритет стадии (всё — как у строки, кроме размера кадра).
#[derive(Clone, Copy)]
pub struct StageParityRequest<'a> {
    /// Контекст GPU исполнителя (то же устройство и тот же драйвер, что у строки).
    pub context: &'a GpuContext,
    /// Параметры переднего прохода строки (уровни, баланс, карта виньетирования устройства).
    pub params: &'a IspParams,
    /// Размер кадра паритета (меньше кадра строки — см. `gpu_executor::staged_work`).
    pub frame_size: PixelSize,
    /// Серия кадров строки (сцена, путь сдвигов, шум).
    pub sequence: SequenceConfig,
    /// Сколько кадров сверить (столько же, сколько кадров отпечатка строки).
    pub frames: u32,
}

/// Измеренный паритет стадии.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StageParityRecord {
    /// Допуск выхода словами (формула на отсчёт).
    pub tolerance: &'static str,
    /// Размер кадра паритета.
    pub width: u32,
    pub height: u32,
    /// Кадров сверено.
    pub frames: u32,
    /// Из них стадия сложила с памятью (остальные начали память заново: выход = вход).
    pub folded_frames: u32,
    /// Сколько сложений обязано быть (иначе паритет вырожден: «выход = вход» сходится всегда).
    pub folds_required: u32,
    /// Наибольший |GPU − CPU| по конечным отсчётам всех кадров (единицы плоскости).
    pub max_abs: f32,
    /// Отсчётов (по всем кадрам) сверх допуска.
    pub over_tolerance: u64,
    /// Отсчётов, где GPU или эталон дали не-число (нарушение при любом допуске).
    pub nan_samples: u64,
    /// Кадров, где решение учёта слоя («сложить» / «начать заново») разошлось с решением учёта эталона.
    pub decision_mismatches: u32,
    /// Расхождения записанной памяти (значения, счёт кадров, метки насыщения) с памятью эталона после каждого кадра.
    pub memory: MemoryMismatches,
    /// Первое нарушение словами (кадр, отсчёт, GPU, CPU; выход раньше памяти) — для подробностей строки.
    pub first_violation: Option<String>,
    /// Что из трудных случаев сверка действительно видела (пакет I): без них зелёный паритет ничего не говорит о
    /// пересветах, нулях и `f16`-денормалях на этом компиляторе. Только в подробностях строки.
    pub coverage: ParityCoverage,
}

/// Расхождения записанной памяти стадии с памятью эталона по всем кадрам (суммы отсчётов, пакет J). В компактной строке — вместе с отсчётами выхода в ячейке
/// «сверх допуска»; раздельно — в подробностях строки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct MemoryMismatches {
    /// Значений памяти вне допуска точности памяти (и не-чисел).
    pub values: u64,
    /// Счётов кадров дальше шага `f16` от эталона (и не-чисел).
    pub counts: u64,
    /// Меток насыщения, не совпавших с эталоном.
    pub marks: u64,
}

impl MemoryMismatches {
    /// Всего расхождений памяти.
    pub fn total(&self) -> u64 {
        self.values + self.counts + self.marks
    }
}

/// Трудные случаи, которые встретились в кадрах паритета (суммы по всем кадрам, кроме [`Self::max_count`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ParityCoverage {
    /// Отсчётов входа на уровне обрезки или выше (пересвет после уровней, виньетирования и баланса).
    pub input_clipped: u64,
    /// Отсчётов входа, равных нулю (обрезка снизу, чёрный).
    pub input_zero: u64,
    /// Отсчётов памяти со значением ноль.
    pub memory_zero: u64,
    /// Отсчётов памяти со значением в денормалях `f16` (0 < |v| < 2⁻¹⁴): там шаг хранения постоянный, а не
    /// относительный.
    pub memory_f16_subnormal: u64,
    /// Отсчётов памяти, помеченных насыщенными.
    pub memory_saturated: u64,
    /// Отсчётов памяти со счётом кадров больше 1 (действительно накопленных).
    pub memory_accumulated: u64,
    /// Наибольший счёт кадров в памяти, округлённый до целого (счёт дробный: сила сложения меньше 1 и хранение в
    /// `f16`; для диагностики «сколько кадров накопилось» целого хватает).
    pub max_count: u32,
}

impl ParityCoverage {
    /// Каких трудных случаев сверка НЕ видела (имена полей; пусто — видела все).
    pub fn gaps(&self) -> Vec<&'static str> {
        [
            ("input_clipped", self.input_clipped),
            ("input_zero", self.input_zero),
            ("memory_zero", self.memory_zero),
            ("memory_f16_subnormal", self.memory_f16_subnormal),
            ("memory_saturated", self.memory_saturated),
            ("memory_accumulated", self.memory_accumulated),
        ]
        .into_iter()
        .filter(|(_, count)| *count == 0)
        .map(|(name, _)| name)
        .collect()
    }
}

impl StageParityRecord {
    /// Паритет держится: ни одного отсчёта выхода сверх допуска, ни одного не-числа, память совпала с эталоном,
    /// решения учёта совпали и сложений достаточно.
    pub fn passed(&self) -> bool {
        self.over_tolerance == 0
            && self.nan_samples == 0
            && self.memory.total() == 0
            && self.decision_mismatches == 0
            && self.folded_frames >= self.folds_required
    }
}

/// Исход паритета стадии.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum StageParityOutcome {
    Measured(StageParityRecord),
    /// Измерить не удалось (ошибка GPU, стадии, эталона): числа нет — это провал, а не «прошло».
    Unavailable {
        reason: String,
    },
}

impl StageParityOutcome {
    /// Нарушение для вердикта строки (`None` — паритет держится).
    pub fn violation(&self) -> Option<String> {
        match self {
            Self::Measured(record) if record.passed() => None,
            Self::Measured(record) => Some(format!(
                "паритет стадии на устройстве: сверх допуска {} отсчётов выхода, не-чисел {}, max |Δ| {:.2e}, \
                 расхождений памяти: значений {}, счёта {}, меток насыщения {}; сложено {}/{} (нужно {}), расхождений \
                 решения учёта {}; первое: {}",
                record.over_tolerance,
                record.nan_samples,
                record.max_abs,
                record.memory.values,
                record.memory.counts,
                record.memory.marks,
                record.folded_frames,
                record.frames,
                record.folds_required,
                record.decision_mismatches,
                record.first_violation.as_deref().unwrap_or("-")
            )),
            Self::Unavailable { reason } => Some(format!("паритет стадии не измерен: {reason}")),
        }
    }

    /// Короткая строка результата (см. модуль).
    pub fn compact_row(&self, name: &str) -> String {
        match self {
            Self::Measured(record) => {
                let verdict = if record.passed() { VERDICT_PASS } else { VERDICT_FAIL };
                // Ячейка «сверх допуска» — отсчёты выхода И памяти вместе (бюджет строки результата); раздельно — в
                // подробностях строки (`memory`).
                let over_tolerance = record.over_tolerance + record.memory.total();
                format!(
                    "{name}|{:.2e}|{over_tolerance}|{}|{}/{}|{verdict}",
                    record.max_abs, record.nan_samples, record.folded_frames, record.frames
                )
            }
            Self::Unavailable { .. } => format!(
                "{name}|{NO_NUMBER_CELL}|{NO_NUMBER_CELL}|{NO_NUMBER_CELL}|{NO_NUMBER_CELL}|{VERDICT_UNAVAILABLE}"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> StageParityRecord {
        StageParityRecord {
            tolerance: "2e-6 + 4e-6·|v|",
            width: 64,
            height: 48,
            frames: 16,
            folded_frames: 15,
            folds_required: 15,
            max_abs: 1.5e-7,
            over_tolerance: 0,
            nan_samples: 0,
            decision_mismatches: 0,
            memory: MemoryMismatches::default(),
            first_violation: None,
            coverage: ParityCoverage::default(),
        }
    }

    #[test]
    fn coverage_names_every_hard_case_the_parity_did_not_see() {
        let empty = ParityCoverage::default();
        assert_eq!(empty.gaps().len(), 6);
        let full = ParityCoverage {
            input_clipped: 1,
            input_zero: 1,
            memory_zero: 1,
            memory_f16_subnormal: 1,
            memory_saturated: 1,
            memory_accumulated: 1,
            max_count: 16,
        };
        assert!(full.gaps().is_empty());
        let no_subnormals = ParityCoverage {
            memory_f16_subnormal: 0,
            ..full
        };
        assert_eq!(no_subnormals.gaps(), ["memory_f16_subnormal"]);
    }

    #[test]
    fn a_clean_record_passes_and_each_defect_alone_fails_it() {
        let clean = StageParityOutcome::Measured(record());
        assert_eq!(clean.violation(), None);
        assert_eq!(clean.compact_row("tvf_nc16b"), "tvf_nc16b|1.50e-7|0|0|15/16|pass");
        let defects = [
            StageParityRecord {
                over_tolerance: 3,
                ..record()
            },
            StageParityRecord {
                nan_samples: 1,
                ..record()
            },
            StageParityRecord {
                decision_mismatches: 1,
                ..record()
            },
            // Вырожденный паритет: всё начиналось заново — «выход = вход» сходится всегда, это не проверка.
            StageParityRecord {
                folded_frames: 0,
                ..record()
            },
            // Пакет J: память, записанная не так, как у эталона (выход при этом в допуске).
            StageParityRecord {
                memory: MemoryMismatches {
                    marks: 2,
                    ..MemoryMismatches::default()
                },
                ..record()
            },
        ];
        for defect in defects {
            let outcome = StageParityOutcome::Measured(defect.clone());
            assert!(outcome.violation().is_some(), "{defect:?}");
            assert!(outcome.compact_row("x").ends_with("|fail"), "{defect:?}");
        }
        let memory_only = StageParityOutcome::Measured(StageParityRecord {
            memory: MemoryMismatches {
                values: 1,
                counts: 2,
                marks: 3,
            },
            ..record()
        });
        assert_eq!(
            memory_only.compact_row("x"),
            "x|1.50e-7|6|0|15/16|fail",
            "память — в ячейке «сверх»"
        );
        assert!(
            memory_only
                .violation()
                .is_some_and(|text| text.contains("значений 1, счёта 2, меток насыщения 3"))
        );
        let unavailable = StageParityOutcome::Unavailable {
            reason: "нет GPU".to_owned(),
        };
        assert!(unavailable.violation().is_some_and(|text| text.contains("нет GPU")));
        assert_eq!(unavailable.compact_row("x"), "x|-|-|-|-|unavailable");
    }
}
