//! Темп телефона из журнала сцены (E51): потерянные очередью кадры, кадры учёта ответов видеокарты и кадры обменов о
//! белой.
//!
//! Это «время железа» — входы (E92): решений здесь нет. Метки — сенсора телефона, как записаны.

use std::collections::{BTreeMap, BTreeSet};

use frame_journal::input_reader::{JournalInput, PaceRecords};

use crate::journal_state::AvailableInputs;

/// Когда телефон учёл ответ видеокарты одного кадра.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhoneAnswer {
    /// Первый кадр, решения которого ответ уже мог изменить.
    pub taken_on_ns: i64,
    /// Место записи среди учтённых ответов: в этом порядке телефон их и забирал.
    pub order: u64,
}

/// Всё, что телефон записал о темпе.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhoneTempoInputs {
    /// Кадры, вытесненные переполнением очереди видоискателя.
    pub overflowed: BTreeSet<i64>,
    /// Метка кадра-источника → когда учтён его ответ. Кадра без записи в таблице нет: телефон его ответ не учёл.
    pub answers: BTreeMap<i64, PhoneAnswer>,
    /// Обмены о белой: кадр, на котором рендер ответил на заявку → кадр, на котором он увидел указание из ответа.
    pub white: BTreeMap<i64, i64>,
}

impl PhoneTempoInputs {
    /// `None` — сборка, снявшая сцену, записей «время железа» не писала.
    pub(crate) fn from_journal(inputs: &AvailableInputs) -> Option<Self> {
        if matches!(inputs.pace_records, PaceRecords::NotWritten) {
            return None;
        }
        let mut tempo = Self::default();
        let mut order = 0_u64;
        // Строки идут по возрастанию сквозного номера (E134) — это и есть порядок учёта.
        for line in &inputs.lines {
            match &line.input {
                JournalInput::QueueOverflow(lost) => {
                    tempo.overflowed.extend(lost.sensor_ns);
                }
                JournalInput::AnswersTaken(taken) => {
                    tempo.answers.insert(
                        taken.source.sensor_ns,
                        PhoneAnswer {
                            taken_on_ns: taken.taken_on.sensor_ns,
                            order,
                        },
                    );
                    order += 1;
                }
                JournalInput::WhiteExchange(exchange) => {
                    tempo
                        .white
                        .insert(exchange.answered_on.sensor_ns, exchange.seen_on.sensor_ns);
                }
                _ => {}
            }
        }
        Some(tempo)
    }
}

#[cfg(test)]
mod tests {
    use frame_journal::input_reader::JournalInputs;
    use frame_journal::input_reader::{InputLine, parse_journal_inputs};
    use raw_series::scene::SealCheck;

    use super::*;

    /// Разобранные входы журнала из строк после заголовка `header`.
    fn available(header: &str, body: &[&str]) -> AvailableInputs {
        let text: String = std::iter::once(header)
            .chain(body.iter().copied())
            .map(|line| format!("{line}\n"))
            .collect();
        let parsed = parse_journal_inputs(&text).expect("журнал разбирается");
        let JournalInputs::Available {
            schema,
            lines,
            pace_records,
            ..
        } = parsed
        else {
            panic!("схема 3 несёт входы");
        };
        let lines: Vec<InputLine> = lines;
        AvailableInputs {
            schema,
            file_check: SealCheck::Verified,
            lines,
            ordinal_gaps: Vec::new(),
            unreadable_lines: 0,
            truncated_tail: false,
            pace_records,
        }
    }

    const PACE_HEADER: &str = r#"{"k":"header","schema":3,"pace_records":1}"#;
    /// Ответы: порядок записей (`n`) — не порядок кадров-источников. Потеря очереди и чужая потеря рядом.
    const BODY: [&str; 5] = [
        r#"{"t":1,"n":1,"k":"answers_taken","source":{"seq":5,"sensor_ns":500},"taken_on":{"seq":7,"sensor_ns":700}}"#,
        r#"{"t":2,"n":2,"k":"event","event":"frame_lost","reason":"queue_overflow","seq":6,"sensor_ns":600}"#,
        r#"{"t":3,"n":3,"k":"answers_taken","source":{"seq":4,"sensor_ns":400},"taken_on":{"seq":7,"sensor_ns":700}}"#,
        r#"{"t":4,"n":4,"k":"event","event":"frame_lost","reason":"render_not_live","seq":8,"sensor_ns":800}"#,
        r#"{"t":5,"n":5,"k":"white_exchange","answered_on":{"seq":4,"sensor_ns":400},"seen_on":{"seq":5,"sensor_ns":500}}"#,
    ];

    #[test]
    fn queue_losses_and_answer_order_come_from_the_journal() {
        let tempo = PhoneTempoInputs::from_journal(&available(PACE_HEADER, &BODY)).expect("записи есть");

        assert_eq!(tempo.overflowed, BTreeSet::from([600]), "чужая потеря — не вытеснение");
        assert_eq!(
            tempo.answers.get(&500),
            Some(&PhoneAnswer {
                taken_on_ns: 700,
                order: 0
            })
        );
        assert_eq!(
            tempo.answers.get(&400),
            Some(&PhoneAnswer {
                taken_on_ns: 700,
                order: 1
            }),
            "порядок учёта — порядок записей, а не кадров"
        );
        assert_eq!(tempo.white, BTreeMap::from([(400, 500)]));
    }

    #[test]
    fn a_journal_of_a_build_without_pace_records_is_not_an_empty_tempo() {
        let old = available(r#"{"k":"header","schema":3}"#, &[]);
        assert_eq!(PhoneTempoInputs::from_journal(&old), None);
        let quiet = available(PACE_HEADER, &[]);
        assert_eq!(
            PhoneTempoInputs::from_journal(&quiet),
            Some(PhoneTempoInputs::default()),
            "набор есть, потерь и ответов не было"
        );
    }
}
