//! Тесты признака журнала пакетов в спецификации видеорекордера.

use super::*;

fn sample_spec(packet_journal: PacketJournaling) -> VideoRecorderSpec {
    VideoRecorderSpec {
        target: VideoOutputTarget::FilePath {
            path: "VID_1.mp4".to_owned(),
        },
        width: 1920,
        height: 1080,
        fps: 60,
        bitrate_bps: 30_000_000,
        i_frame_interval_s: 1,
        orientation_hint_degrees: 0,
        codec: VideoCodecKind::Hevc,
        color: VideoRecorderColor::Sdr8Bt709,
        audio: VideoAudioTrackSpec::Disabled,
        packet_journal,
        packet_journal_backend: PacketJournalBackend::SystemMp4,
    }
}

#[test]
fn packet_journaling_is_off_by_default_and_each_level_says_what_it_needs() {
    assert_eq!(PacketJournaling::default(), PacketJournaling::Off);
    assert!(!PacketJournaling::Off.writes_packets());
    assert!(!PacketJournaling::Off.writes_timing());
    assert!(PacketJournaling::Packets.writes_packets());
    assert!(!PacketJournaling::Packets.writes_timing());
    assert!(PacketJournaling::PacketsAndTiming.writes_packets());
    assert!(PacketJournaling::PacketsAndTiming.writes_timing());
}

#[test]
fn wire_codes_are_the_numbers_kotlin_expects() {
    assert_eq!(PacketJournaling::Off.wire_code(), 0);
    assert_eq!(PacketJournaling::Packets.wire_code(), 1);
    assert_eq!(PacketJournaling::PacketsAndTiming.wire_code(), 2);
    assert_eq!(PacketJournalBackend::SystemMp4.wire_code(), 0);
    assert_eq!(PacketJournalBackend::RustMov.wire_code(), 1);
    assert_eq!(PacketJournalBackend::RustMp4.wire_code(), 2);
}

#[test]
fn every_backend_code_round_trips_and_an_unknown_one_is_refused() {
    for backend in [
        PacketJournalBackend::SystemMp4,
        PacketJournalBackend::RustMov,
        PacketJournalBackend::RustMp4,
    ] {
        assert_eq!(PacketJournalBackend::from_wire_code(backend.wire_code()), Some(backend));
    }
    assert_eq!(PacketJournalBackend::from_wire_code(3), None);
    assert_eq!(PacketJournalBackend::from_wire_code(-1), None);
}

#[test]
fn spec_round_trips_the_journal_level_and_backend_through_json() {
    let mut spec = sample_spec(PacketJournaling::PacketsAndTiming);
    spec.packet_journal_backend = PacketJournalBackend::RustMp4;
    let json = serde_json::to_string(&spec).expect("сериализация");
    assert!(json.contains(r#""packet_journal":"packets_and_timing""#), "{json}");
    assert!(json.contains(r#""packet_journal_backend":"rust_mp4""#), "{json}");
    let back: VideoRecorderSpec = serde_json::from_str(&json).expect("разбор");
    assert_eq!(back.packet_journal, PacketJournaling::PacketsAndTiming);
    assert_eq!(back.packet_journal_backend, PacketJournalBackend::RustMp4);
}

#[test]
fn spec_without_the_journal_fields_keeps_the_journal_off_on_the_system_muxer() {
    let mut value = serde_json::to_value(sample_spec(PacketJournaling::Packets)).expect("в значение");
    let object = value.as_object_mut().expect("объект");
    object.remove("packet_journal").expect("поле было");
    object.remove("packet_journal_backend").expect("поле было");
    let back: VideoRecorderSpec = serde_json::from_value(value).expect("разбор без полей");
    assert_eq!(back.packet_journal, PacketJournaling::Off);
    assert_eq!(back.packet_journal_backend, PacketJournalBackend::SystemMp4);
}
