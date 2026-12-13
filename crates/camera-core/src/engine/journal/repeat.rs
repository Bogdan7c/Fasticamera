//! Память повтора состояния (FR36): «для какого файла журнала и после какого включения слоя полное состояние записано».
//!
//! # Зачем
//! Записи `ae_request`, `white_state`, `focus_state` пишутся только при изменении. Файл журнала начинается с
//! предыстории в пару секунд: если запрос, белое или фокус не менялись, в файле не было бы ни одной записи о них, и
//! кадры ссылались бы на номер запроса, которого в файле нет (E41). Решение владельца (FR36): состояние повторяет
//! САМ продюсер, а журнал лишь сообщает «начался новый файл» ([`JournalSink::file_epoch`]). Образец — память
//! `processing_params` в render-loop.
//!
//! # Правила
//! * повтор нужен на первом событии каждого нового файла ([`RepeatReason::JournalFileStart`]) и на первом событии
//!   после включения слоя при работающей камере ([`RepeatReason::LayerEnabled`]);
//! * слой выключен — память стёрта и больше ничего не делается (ни чтения номера файла, ни сборки записи, E13);
//! * запись любой причины, которая уже несёт полное состояние, повтор гасит: на одно событие одна запись;
//! * номер файла читается ОДИН раз за проверку и им же помечается запись: файл, открывшийся между чтением и
//!   записью, не теряется, а вызовет повтор на следующем событии;
//! * память ничего не возвращает решениям движка (E10): это только наблюдение. У каждого слоя своя память: слои
//!   включаются независимо.
//!
//! Живёт рядом с записями, а не в доменных владельцах (запрос, белое, фокус): им про журнал знать не нужно.

use frame_journal::{JournalFileEpoch, JournalLayer, JournalSink};

/// Почему состояние надо записать повторно.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine) enum RepeatReason {
    /// Слой включили при работающей камере: в файле о состоянии ещё нет ничего.
    LayerEnabled,
    /// Начался новый файл журнала: предыстория файла не должна быть пустой.
    JournalFileStart,
}

/// Что обязан продюсер журналу на этом событии помимо собственного повода записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::engine) struct RepeatCheck {
    /// Номер файла, замеченный на этом событии (им помечается запись, если она будет).
    observed_epoch: JournalFileEpoch,
    /// Повтор нужен и по какой причине; `None` — полное состояние для этого файла уже записано.
    pub(in crate::engine) owed: Option<RepeatReason>,
}

/// Для какого файла записано полное состояние одного слоя.
#[derive(Debug)]
pub(in crate::engine) struct RepeatLedger {
    layer: JournalLayer,
    /// Номер файла, на котором записано полное состояние. `None` — слой выключен или с его включения ничего не
    /// записано.
    written_for_epoch: Option<JournalFileEpoch>,
}

impl RepeatLedger {
    /// Память для слоя `layer`: повтор нужен, пока слой включён.
    pub(in crate::engine) const fn new(layer: JournalLayer) -> Self {
        Self {
            layer,
            written_for_epoch: None,
        }
    }

    /// Проверка на очередном событии. `None` — слой выключен: память стёрта, делать нечего.
    pub(in crate::engine) fn check(&mut self, sink: &JournalSink) -> Option<RepeatCheck> {
        if !sink.is_layer_active(self.layer) {
            self.written_for_epoch = None;
            return None;
        }
        let observed_epoch = sink.file_epoch();
        let owed = match self.written_for_epoch {
            None => Some(RepeatReason::LayerEnabled),
            Some(written_for) if written_for != observed_epoch => Some(RepeatReason::JournalFileStart),
            Some(_) => None,
        };
        Some(RepeatCheck { observed_epoch, owed })
    }

    /// Запись с полным состоянием (любой причины) отдана приёмнику: для файла `check.observed_epoch` повтор не нужен.
    pub(in crate::engine) fn note_written(&mut self, check: RepeatCheck) {
        self.written_for_epoch = Some(check.observed_epoch);
    }
}

#[cfg(test)]
mod tests {
    use frame_journal::{JournalDesired, LayerSet};

    use super::*;
    use crate::journal_test_support::JournalProbe;

    #[test]
    fn a_disabled_sink_owes_nothing_and_the_memory_is_forgotten() {
        let mut ledger = RepeatLedger::new(JournalLayer::Exposure);
        ledger.written_for_epoch = Some(JournalSink::disabled().file_epoch());

        assert_eq!(ledger.check(&JournalSink::disabled()), None);
        assert_eq!(ledger.written_for_epoch, None, "слой выключен — память стёрта");
    }

    #[test]
    fn the_layer_owes_one_repeat_until_it_is_written_and_again_after_off_and_on() {
        let probe = JournalProbe::new(JournalDesired::enabled(LayerSet::empty().with(JournalLayer::Exposure)));
        let sink = probe.sink();
        let mut ledger = RepeatLedger::new(JournalLayer::Exposure);

        let first = ledger.check(&sink).expect("слой включён");
        assert_eq!(first.owed, Some(RepeatReason::LayerEnabled));
        assert_eq!(
            ledger.check(&sink).expect("слой включён").owed,
            Some(RepeatReason::LayerEnabled),
            "пока запись не отдана, долг не гасится"
        );
        ledger.note_written(first);
        assert_eq!(ledger.check(&sink).expect("слой включён").owed, None);

        probe.set_desired(JournalDesired::enabled(LayerSet::empty()));
        assert_eq!(ledger.check(&sink), None, "слой выключен: делать нечего");
        probe.set_desired(JournalDesired::enabled(LayerSet::empty().with(JournalLayer::Exposure)));
        assert_eq!(
            ledger.check(&sink).expect("слой включён").owed,
            Some(RepeatReason::LayerEnabled),
            "включили снова — повтор снова"
        );
    }

    #[test]
    fn a_file_opened_between_the_check_and_the_write_is_not_forgotten() {
        let probe = JournalProbe::new(JournalDesired::enabled(LayerSet::empty().with(JournalLayer::White)));
        let sink = probe.sink();
        let mut ledger = RepeatLedger::new(JournalLayer::White);
        let before_file = ledger.check(&sink).expect("слой включён");
        ledger.note_written(before_file);

        // Файл открывается МЕЖДУ проверкой и записью: запись помечена прежним номером файла.
        let in_flight = ledger.check(&sink).expect("слой включён");
        let path = crate::journal_test_support::started_path(probe.start_recording());
        ledger.note_written(in_flight);

        let next = ledger.check(&sink).expect("слой включён");
        assert_eq!(next.owed, Some(RepeatReason::JournalFileStart));
        ledger.note_written(next);
        assert_eq!(
            ledger.check(&sink).expect("слой включён").owed,
            None,
            "повтор один на файл"
        );
        probe.finish(&path);
    }
}
