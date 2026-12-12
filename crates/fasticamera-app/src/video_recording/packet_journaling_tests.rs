//! Тесты выбора уровня журнала пакетов: от состояния настоящего журнала записи.

use frame_journal::BeginOutcome;
use frame_journal::record::MuxerBackend;
use settings_contract::{DebugSettings, FlightRecorderSwitch};
use shell_contract::video_recorder::{PacketJournalBackend, PacketJournaling};

use super::{packet_journaling_level, platform_backend};
use crate::flight_recorder::RecordingJournal;
use crate::flight_recorder::launch::FlightRecorderSection;
use crate::flight_recorder::service_wiring::FlightRecorder;
use crate::flight_recorder::test_support::{IDLE_TIMEOUT, TempDirectory, sample_start, test_identity};

/// Журнал над `directory`, включённый запуском (`on`) с набором слоёв `layers_json` (JSON-значение поля `layers`).
/// Ждёт, пока управляющий поток применит желаемое состояние (запуск `on` включает журнал не мгновенно).
fn settle_recorder(recorder: &FlightRecorder) {
    let link = recorder.link().clone();
    link.post_debug_settings(DebugSettings::default().with_recorder(FlightRecorderSwitch::Off));
    assert!(link.wait_until_idle(IDLE_TIMEOUT));
}

fn recorder_with_layers(directory: &TempDirectory, layers_json: &str) -> FlightRecorder {
    let section: FlightRecorderSection = serde_json::from_str(&format!(
        r#"{{"directory": {:?}, "launch_override": "on", "layers": {layers_json}}}"#,
        directory.path().to_string_lossy()
    ))
    .expect("секция разбирается");
    let launch = section.validate().expect("секция верна");
    let recorder = FlightRecorder::start(&launch, test_identity());
    settle_recorder(&recorder);
    recorder
}

fn opened(recording: &RecordingJournal) {
    assert!(
        matches!(
            recording.begin(|_| sample_start("VID_1.mp4")),
            BeginOutcome::Started { .. }
        ),
        "журнал должен открыться"
    );
}

#[test]
fn a_recording_without_an_open_journal_gets_the_off_level() {
    let directory = TempDirectory::new("level-off");
    let recorder = recorder_with_layers(&directory, r#""none""#);
    let recording = recorder.link().recording_journal();
    // Журнал включён, но запись ещё не открыта.
    assert_eq!(
        packet_journaling_level(&recording, MuxerBackend::SystemMp4),
        PacketJournaling::Off
    );
    assert_eq!(
        packet_journaling_level(&RecordingJournal::default(), MuxerBackend::RustMov),
        PacketJournaling::Off
    );
}

#[test]
fn an_open_journal_without_the_speed_layer_gets_only_packets() {
    let directory = TempDirectory::new("level-packets");
    let recorder = recorder_with_layers(&directory, r#""none""#);
    let recording = recorder.link().recording_journal();
    opened(&recording);
    assert_eq!(
        packet_journaling_level(&recording, MuxerBackend::SystemMp4),
        PacketJournaling::Packets
    );
    let _ = recording.end();
}

#[test]
fn an_open_journal_with_the_speed_layer_gets_packets_and_timing_for_every_backend() {
    let directory = TempDirectory::new("level-timing");
    let recorder = recorder_with_layers(&directory, r#"["speed_encoder"]"#);
    let recording = recorder.link().recording_journal();
    opened(&recording);
    for backend in [MuxerBackend::SystemMp4, MuxerBackend::RustMov, MuxerBackend::RustMp4] {
        assert_eq!(
            packet_journaling_level(&recording, backend),
            PacketJournaling::PacketsAndTiming
        );
    }
    let _ = recording.end();
}

#[test]
fn a_layer_other_than_the_speed_one_does_not_turn_the_timing_on() {
    let directory = TempDirectory::new("level-other-layer");
    let recorder = recorder_with_layers(&directory, r#"["processing_zoom"]"#);
    let recording = recorder.link().recording_journal();
    opened(&recording);
    assert_eq!(
        packet_journaling_level(&recording, MuxerBackend::RustMp4),
        PacketJournaling::Packets
    );
    let _ = recording.end();
}

#[test]
fn every_journal_backend_has_its_platform_twin() {
    assert_eq!(
        platform_backend(MuxerBackend::SystemMp4),
        PacketJournalBackend::SystemMp4
    );
    assert_eq!(platform_backend(MuxerBackend::RustMov), PacketJournalBackend::RustMov);
    assert_eq!(platform_backend(MuxerBackend::RustMp4), PacketJournalBackend::RustMp4);
}
