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
    }
}

#[test]
fn packet_journaling_is_off_by_default_and_only_on_means_on() {
    assert_eq!(PacketJournaling::default(), PacketJournaling::Off);
    assert!(!PacketJournaling::Off.is_on());
    assert!(PacketJournaling::On.is_on());
}

#[test]
fn spec_round_trips_the_journal_flag_through_json() {
    let json = serde_json::to_string(&sample_spec(PacketJournaling::On)).expect("сериализация");
    assert!(json.contains(r#""packet_journal":"on""#), "{json}");
    let back: VideoRecorderSpec = serde_json::from_str(&json).expect("разбор");
    assert_eq!(back.packet_journal, PacketJournaling::On);
}

#[test]
fn spec_without_the_field_keeps_the_journal_off() {
    let mut value = serde_json::to_value(sample_spec(PacketJournaling::On)).expect("в значение");
    value
        .as_object_mut()
        .expect("объект")
        .remove("packet_journal")
        .expect("поле было");
    let back: VideoRecorderSpec = serde_json::from_value(value).expect("разбор без поля");
    assert_eq!(back.packet_journal, PacketJournaling::Off);
}
