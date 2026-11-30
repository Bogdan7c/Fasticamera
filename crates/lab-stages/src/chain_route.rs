//! Раскладка буферов внутри цепочки стадий: какой буфер читает и пишет каждая включённая стадия, чтобы итог
//! лёг в мозаику без единой полнокадровой копии (сессия 04a плана `denoise`, находка I3-01).
//!
//! # Откуда буферы
//! Цепочка V4 одалживает цепочке стадий буферы по её режиму (`isp_vulkan::quality::MosaicStageAccess`):
//! * все стадии поэлементные → один буфер (мозаика), каждая правит его на месте;
//! * есть хоть одна стадия «чтение соседей» → три буфера: вход (выход уровней), черновик и выход (мозаика).
//!
//! # Пинг-понг
//! Данные кадра в каждый момент живут ровно в одном буфере («текущий»). Поэлементная стадия правит текущий на
//! месте. Стадия «чтение соседей» читает текущий и пишет в другой буфер — он становится текущим. Последняя запись
//! обязана попасть в выход, поэтому цель стадии зависит от того, сколько читающих соседей стадий осталось
//! (`r`, включая эту):
//! * `r` нечётно → выход;
//! * `r` чётно → не выход: со входа — в черновик, с выхода — во вход.
//!
//! Нечётное число читающих: вход → выход → вход → … → выход. Чётное: вход → черновик → выход → вход → … → выход.
//! Свободный третий буфер шага отдаётся стадии черновиком: живые данные только в текущем, остальные свободны.
//! Поэлементные стадии до первой читающей правят вход (цепочка V4 после прохода стадий его не читает — контракт
//! шва), после последней — выход.

use isp_vulkan::quality::{MosaicStageAccess, QualityError};

/// Буфер кадра, одолженный цепочке стадий цепочкой V4.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChainBuffer {
    /// Выход уровней (только в режиме «чтение соседей»).
    Input,
    /// Черновик (только в режиме «чтение соседей»).
    Scratch,
    /// Мозаика: её прочтёт Menon (в поэлементном режиме — единственный буфер).
    Output,
}

/// Какие буферы получает одна стадия цепочки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StageStep {
    /// Поэлементная стадия правит `buffer` на месте.
    InPlace {
        /// Текущий буфер данных кадра.
        buffer: ChainBuffer,
    },
    /// Стадия «чтение соседей»: читает `input`, пишет весь `output`, `scratch` — свободный третий буфер.
    ReadNeighbours {
        /// Текущий буфер данных кадра.
        input: ChainBuffer,
        /// Свободный буфер (содержимое не определено).
        scratch: ChainBuffer,
        /// Куда стадия пишет (станет текущим).
        output: ChainBuffer,
    },
}

/// Нарушение инварианта раскладки: шагу «чтение соседей» не нашлось третьего буфера, свободного и от входа, и от
/// выхода. Бывает только при входе = выходу шага (чтение соседей на месте — гонка), чего `plan_steps` не строит;
/// если когда-нибудь построит — кадр отвергается до первой команды, а не получает черновиком занятый буфер.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct NoFreeScratch {
    /// Вход шага.
    pub(crate) input: ChainBuffer,
    /// Выход шага.
    pub(crate) output: ChainBuffer,
}

impl From<NoFreeScratch> for QualityError {
    fn from(violation: NoFreeScratch) -> Self {
        QualityError::InvalidInput {
            what: format!(
                "раскладка цепочки стадий нарушила инвариант: шаг «чтение соседей» читает {:?} и пишет {:?} — \
                 свободного черновика нет",
                violation.input, violation.output
            ),
        }
    }
}

/// Режим цепочки для цепочки V4: «чтение соседей», если такая стадия есть среди включённых.
pub(crate) fn chain_access(stage_accesses: &[MosaicStageAccess]) -> MosaicStageAccess {
    if stage_accesses.contains(&MosaicStageAccess::ReadNeighbours) {
        MosaicStageAccess::ReadNeighbours
    } else {
        MosaicStageAccess::InPlace
    }
}

/// Шаги цепочки по режимам включённых стадий (в их порядке). См. модуль. Ошибка — только нарушение инварианта
/// раскладки ([`NoFreeScratch`]).
pub(crate) fn plan_steps(stage_accesses: &[MosaicStageAccess]) -> Result<Vec<StageStep>, NoFreeScratch> {
    let mut remaining_readers = stage_accesses
        .iter()
        .filter(|access| **access == MosaicStageAccess::ReadNeighbours)
        .count();
    // Без читающих соседей цепочке V4 одалживает только мозаику: данные с самого начала в выходе.
    let mut current = if remaining_readers == 0 {
        ChainBuffer::Output
    } else {
        ChainBuffer::Input
    };
    stage_accesses
        .iter()
        .map(|access| match access {
            MosaicStageAccess::InPlace => Ok(StageStep::InPlace { buffer: current }),
            MosaicStageAccess::ReadNeighbours => {
                let output = reader_target(current, remaining_readers);
                let step = StageStep::ReadNeighbours {
                    input: current,
                    scratch: third_buffer(current, output)?,
                    output,
                };
                current = output;
                remaining_readers -= 1;
                Ok(step)
            }
        })
        .collect()
}

/// Куда пишет читающая соседей стадия, если вместе с ней осталось `remaining_readers` таких стадий.
fn reader_target(current: ChainBuffer, remaining_readers: usize) -> ChainBuffer {
    if remaining_readers % 2 == 1 {
        // Нечётный остаток: до выхода нечётное число шагов — пишем в выход (следующая пара вернёт сюда же).
        ChainBuffer::Output
    } else if current == ChainBuffer::Input {
        // Чётный остаток со входа: обход через черновик, чтобы последняя запись пришлась на выход.
        ChainBuffer::Scratch
    } else {
        // Чётный остаток с выхода: вход уже прочитан и свободен.
        ChainBuffer::Input
    }
}

/// Буфер, не занятый ни входом, ни выходом шага. Вход = выходу — нарушение инварианта: отказ, а не «какой-нибудь»
/// буфер (молча отданный черновиком занятый буфер дал бы гонку или испорченный кадр).
fn third_buffer(input: ChainBuffer, output: ChainBuffer) -> Result<ChainBuffer, NoFreeScratch> {
    if input == output {
        return Err(NoFreeScratch { input, output });
    }
    // Из трёх буферов, двое из которых различны и заняты, ровно один свободен.
    [ChainBuffer::Input, ChainBuffer::Scratch, ChainBuffer::Output]
        .into_iter()
        .find(|buffer| *buffer != input && *buffer != output)
        .ok_or(NoFreeScratch { input, output })
}

#[cfg(test)]
mod tests {
    use super::*;

    use MosaicStageAccess::{InPlace, ReadNeighbours};

    /// Все последовательности режимов длины `length`.
    fn sequences(length: usize) -> Vec<Vec<MosaicStageAccess>> {
        (0..1_usize << length)
            .map(|bits| {
                (0..length)
                    .map(|position| {
                        if bits >> position & 1 == 1 {
                            ReadNeighbours
                        } else {
                            InPlace
                        }
                    })
                    .collect()
            })
            .collect()
    }

    /// Прогоняет шаги на «версиях»: в каком буфере лежит итог какого шага. Проверяет, что каждая стадия читает
    /// последнюю версию, читающая соседей пишет не туда, откуда читает, черновик свободен, а итог — в выходе.
    fn simulate(stages: &[MosaicStageAccess]) {
        let steps = plan_steps(stages).expect("раскладка без нарушений инварианта");
        assert_eq!(
            steps.len(),
            stages.len(),
            "{stages:?}: шагов больше стадий — значит, есть копия"
        );
        let readers = stages.iter().filter(|access| **access == ReadNeighbours).count();
        // Версия 0 — выход уровней: во входе, если есть читающие, иначе в мозаике.
        let mut latest_in = if readers == 0 {
            ChainBuffer::Output
        } else {
            ChainBuffer::Input
        };
        for (step, access) in steps.iter().zip(stages) {
            match (*step, *access) {
                (StageStep::InPlace { buffer }, InPlace) => {
                    assert_eq!(
                        buffer, latest_in,
                        "{stages:?}: поэлементная стадия правит не текущий буфер"
                    );
                }
                (StageStep::ReadNeighbours { input, scratch, output }, ReadNeighbours) => {
                    assert_eq!(input, latest_in, "{stages:?}: стадия читает устаревший буфер");
                    assert_ne!(input, output, "{stages:?}: чтение соседей на месте — гонка");
                    assert!(scratch != input && scratch != output, "{stages:?}: черновик занят");
                    latest_in = output;
                }
                (step, access) => panic!("{stages:?}: шаг {step:?} не того режима, что стадия {access:?}"),
            }
        }
        assert_eq!(latest_in, ChainBuffer::Output, "{stages:?}: итог цепочки не в мозаике");
    }

    #[test]
    fn every_sequence_up_to_six_stages_ends_in_the_mosaic_without_copies() {
        for length in 0..=6 {
            for stages in sequences(length) {
                simulate(&stages);
            }
        }
    }

    #[test]
    fn odd_readers_ping_pong_through_the_input_and_even_readers_through_the_scratch() {
        let buffers = |stages: &[MosaicStageAccess]| -> Vec<(ChainBuffer, ChainBuffer)> {
            plan_steps(stages)
                .expect("раскладка без нарушений инварианта")
                .into_iter()
                .filter_map(|step| match step {
                    StageStep::ReadNeighbours { input, output, .. } => Some((input, output)),
                    StageStep::InPlace { .. } => None,
                })
                .collect()
        };
        use ChainBuffer::{Input, Output, Scratch};
        assert_eq!(buffers(&[ReadNeighbours]), [(Input, Output)]);
        assert_eq!(buffers(&[ReadNeighbours; 2]), [(Input, Scratch), (Scratch, Output)]);
        assert_eq!(
            buffers(&[ReadNeighbours; 3]),
            [(Input, Output), (Output, Input), (Input, Output)]
        );
    }

    #[test]
    fn chain_reads_neighbours_when_any_enabled_stage_does() {
        assert_eq!(chain_access(&[]), InPlace);
        assert_eq!(chain_access(&[InPlace, InPlace]), InPlace);
        assert_eq!(chain_access(&[InPlace, ReadNeighbours]), ReadNeighbours);
        // Без читающих соседей всё на месте, в мозаике: цепочке V4 хватит одной плоскости.
        assert_eq!(
            plan_steps(&[InPlace, InPlace]),
            Ok(vec![
                StageStep::InPlace {
                    buffer: ChainBuffer::Output
                };
                2
            ])
        );
    }

    #[test]
    fn a_step_reading_and_writing_one_buffer_is_refused_instead_of_getting_a_busy_scratch() {
        for buffer in [ChainBuffer::Input, ChainBuffer::Scratch, ChainBuffer::Output] {
            assert_eq!(
                third_buffer(buffer, buffer),
                Err(NoFreeScratch {
                    input: buffer,
                    output: buffer
                }),
                "{buffer:?}: шаг на месте должен отказать"
            );
        }
        // Отказ доходит до стадий как ошибка кадра, а не паника.
        let error = QualityError::from(NoFreeScratch {
            input: ChainBuffer::Output,
            output: ChainBuffer::Output,
        });
        assert!(
            matches!(&error, QualityError::InvalidInput { what } if what.contains("инвариант")),
            "{error}"
        );
        // Различные вход и выход получают третий буфер.
        assert_eq!(
            third_buffer(ChainBuffer::Input, ChainBuffer::Output),
            Ok(ChainBuffer::Scratch)
        );
        assert_eq!(
            third_buffer(ChainBuffer::Scratch, ChainBuffer::Output),
            Ok(ChainBuffer::Input)
        );
    }
}
