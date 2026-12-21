//! Помощники тестов лент входов: настоящий журнал приложения (служба, файл на диске) и чтение его входов настоящим
//! читателем входов. Тесты проверяют то, что лежит в ФАЙЛЕ, а не то, что лента «вызвала».

use std::path::PathBuf;

use frame_journal::input_reader::{InputLine, JournalInputs, read_journal_inputs};
use frame_journal::record::InputKind;
use frame_journal::{BeginOutcome, JournalSink};
use settings_contract::{DebugSettings, FlightRecorderSwitch};

use crate::flight_recorder::RecordingJournal;
use crate::flight_recorder::service_wiring::FlightRecorder;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, sample_start, start_recorder};

/// Включённый журнал над временным каталогом: файлы открываются и закрываются по просьбе теста.
pub(super) struct LiveJournal {
    // Каталог живёт, пока живёт журнал.
    _directory: TempDirectory,
    recorder: FlightRecorder,
}

/// Открытый файл журнала.
pub(super) struct OpenFile {
    recording: RecordingJournal,
    path: PathBuf,
}

impl LiveJournal {
    /// Журнал включён настройкой: приёмник принимает основу и копит двухсекундную предысторию.
    pub(super) fn start(label: &str) -> Self {
        let directory = TempDirectory::new(label);
        let recorder = start_recorder(directory.path(), None);
        // Включает журнал так же, как настройка «Flight Recorder: On» (в тесте нет настроек, поэтому шлём напрямую).
        recorder
            .link()
            .post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::On));
        assert!(recorder.link().wait_until_idle(IDLE_TIMEOUT), "журнал принял включение");
        Self {
            _directory: directory,
            recorder,
        }
    }

    pub(super) fn sink(&self) -> JournalSink {
        self.recorder.link().sink().clone()
    }

    /// Открывает файл журнала записи `name` (номер файла приёмника растёт).
    pub(super) fn open_file(&self, name: &str) -> OpenFile {
        let recording = self.recorder.link().recording_journal();
        let outcome = recording.begin(|_| sample_start(name));
        let BeginOutcome::Started { path } = outcome else {
            panic!("файл журнала {name} не открылся: {outcome:?}");
        };
        OpenFile { recording, path }
    }
}

impl OpenFile {
    /// Закрывает файл и читает его входы по возрастанию `n`.
    pub(super) fn close_and_read(self) -> Vec<InputLine> {
        self.recording.end().expect("журнал закрыт");
        match read_journal_inputs(&self.path).expect("журнал читается как журнал входов") {
            JournalInputs::Available { lines, .. } => lines,
            JournalInputs::PredatesInputs { schema } => panic!("схема {schema} старше входов"),
        }
    }
}

/// Номера и виды входов: коротко для сравнения порядка.
pub(super) fn kinds_of(lines: &[InputLine]) -> Vec<InputKind> {
    lines.iter().map(|line| line.input.kind()).collect()
}
