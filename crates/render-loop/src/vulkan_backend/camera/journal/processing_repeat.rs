//! Память камеры о том, что записано в журнал про параметры обработки (`processing_params`), и повтор состояния.
//!
//! # Зачем
//! `processing_params` пишется только при изменении (пересчёт параметров, смена набора стадий). Файл журнала начинается
//! с предыстории в пару секунд, поэтому, если поток открылся раньше и ничего не менялось, в файле не было бы ни одной
//! записи об обработке. Решение владельца (FR36): состояние повторяет САМА камера, а журнал лишь сообщает «начался новый
//! файл» (`JournalSink::file_epoch`). Здесь живёт память «для какого файла и после какого включения слоя полное состояние
//! уже записано».
//!
//! # Правила
//! * повтор нужен на первом обработанном кадре каждого нового файла (`journal_file_start`) и на первом кадре после
//!   включения слоя `processing_zoom` при работающей камере (`layer_enabled`);
//! * слой выключен — память стирается и больше ничего не делается (ни чтения номера файла, ни сборки записи, E13);
//! * запись другой причины (пересчёт, смена набора стадий) уже несёт полное состояние и повтор гасит: на одном кадре одна
//!   запись, с причиной исходного события;
//! * номер файла читается ОДИН раз за кадр и им же помечается запись: номер, выросший между чтением и записью, не
//!   потеряется, а вызовет повтор на следующем кадре;
//! * это наблюдение (E10): память ничего не возвращает решениям конвейера и не трогает счётчики диагностики.

use frame_journal::record::ProcessingParamsCause;
use frame_journal::{JournalFileEpoch, JournalLayer, JournalSink};

/// Что обязана камера журналу на этом кадре помимо собственного повода записи.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct RepeatCheck {
    /// Номер файла, замеченный на этом кадре (им помечается запись, если она будет).
    pub observed_epoch: JournalFileEpoch,
    /// Повтор нужен и по какой причине; `None` — полное состояние для этого файла уже записано.
    pub owed: Option<ProcessingParamsCause>,
}

/// Для какого файла записано полное состояние обработки.
#[derive(Debug, Default)]
pub(super) struct ProcessingParamsRepeat {
    /// Номер файла, на котором записано полное состояние. `None` — слой выключен или ещё ничего не записано с его
    /// включения.
    written_for_epoch: Option<JournalFileEpoch>,
}

impl ProcessingParamsRepeat {
    /// Проверка на очередном обработанном кадре. `None` — слой `processing_zoom` выключен: память стёрта, делать нечего.
    pub(super) fn check(&mut self, sink: &JournalSink) -> Option<RepeatCheck> {
        if !sink.is_layer_active(JournalLayer::ProcessingZoom) {
            self.written_for_epoch = None;
            return None;
        }
        let observed_epoch = sink.file_epoch();
        let owed = match self.written_for_epoch {
            None => Some(ProcessingParamsCause::LayerEnabled),
            Some(written_for) if written_for != observed_epoch => Some(ProcessingParamsCause::JournalFileStart),
            Some(_) => None,
        };
        Some(RepeatCheck { observed_epoch, owed })
    }

    /// Запись с полным состоянием (любой причины) отдана приёмнику: для файла `check.observed_epoch` повтор не нужен.
    pub(super) fn note_written(&mut self, check: RepeatCheck) {
        self.written_for_epoch = Some(check.observed_epoch);
    }
}

#[cfg(test)]
mod tests {
    use frame_journal::{JournalConfig, JournalDesired, LayerSet};

    use super::super::test_probe::JournalProbe;
    use super::*;

    fn layer_on() -> JournalDesired {
        JournalDesired::enabled(LayerSet::empty().with(JournalLayer::ProcessingZoom))
    }

    #[test]
    fn a_disabled_sink_owes_nothing_and_the_memory_is_forgotten() {
        let mut memory = ProcessingParamsRepeat {
            written_for_epoch: Some(JournalFileEpoch::default()),
        };
        assert_eq!(memory.check(&JournalSink::disabled()), None);
        assert_eq!(memory.written_for_epoch, None, "слой выключен — память стёрта");
    }

    #[test]
    fn the_layer_turning_on_owes_one_repeat_until_it_is_written_and_again_after_off_and_on() {
        let probe = JournalProbe::idle_with("repeat-layer", layer_on(), JournalProbe::quick_config());
        let sink = probe.sink();
        let mut memory = ProcessingParamsRepeat::default();

        let first = memory.check(&sink).unwrap();
        assert_eq!(first.owed, Some(ProcessingParamsCause::LayerEnabled));
        assert_eq!(
            memory.check(&sink).unwrap().owed,
            Some(ProcessingParamsCause::LayerEnabled),
            "пока запись не отдана, долг не гасится"
        );
        memory.note_written(first);
        assert_eq!(memory.check(&sink).unwrap().owed, None, "после записи долга нет");

        probe.set_desired(JournalDesired::enabled(LayerSet::empty()));
        assert_eq!(memory.check(&sink), None, "слой выключен: делать нечего");
        probe.set_desired(layer_on());
        assert_eq!(
            memory.check(&sink).unwrap().owed,
            Some(ProcessingParamsCause::LayerEnabled),
            "включили снова — повтор снова"
        );
    }

    #[test]
    fn every_new_file_owes_one_repeat_and_a_file_opened_between_check_and_write_is_not_forgotten() {
        let mut probe = JournalProbe::idle_with("repeat-file", layer_on(), JournalConfig::default());
        let sink = probe.sink();
        let mut memory = ProcessingParamsRepeat::default();
        let before_file = memory.check(&sink).unwrap();
        memory.note_written(before_file);
        assert_eq!(memory.check(&sink).unwrap().owed, None);

        // Файл открывается МЕЖДУ проверкой кадра и записью: запись помечена прежним номером файла.
        let in_flight = memory.check(&sink).unwrap();
        probe.begin_recording();
        memory.note_written(in_flight);
        let next_frame = memory.check(&sink).unwrap();
        assert_eq!(next_frame.owed, Some(ProcessingParamsCause::JournalFileStart));
        memory.note_written(next_frame);
        assert_eq!(memory.check(&sink).unwrap().owed, None, "повтор один на файл");

        probe.finish_current_file();
        assert_eq!(
            memory.check(&sink).unwrap().owed,
            None,
            "конец записи повтора не требует"
        );
        probe.begin_recording();
        assert_eq!(
            memory.check(&sink).unwrap().owed,
            Some(ProcessingParamsCause::JournalFileStart),
            "второй файл — снова повтор"
        );
    }
}
