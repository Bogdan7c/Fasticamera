//! Выбор муксера файла: один и тот же ответ для порта кодера и для заголовка журнала.

use frame_journal::record::MuxerBackend;
use shell_contract::video_recorder::SystemMuxerAvailability;
use video_contract::{AudioFormat, ContainerFormat, Mp4MuxerBackend, PcmBitDepth};

use super::FileMuxer;

const AAC: AudioFormat = AudioFormat::Aac {
    bitrate_kbps: video_contract::AacBitrateKbps::Kbps256,
};
const WAV: AudioFormat = AudioFormat::WavLpcm {
    bits: PcmBitDepth::Bits24,
};

#[test]
fn the_muxer_follows_the_container_the_audio_format_and_the_chosen_mp4_backend() {
    let cases = [
        (
            ContainerFormat::Mp4,
            AAC,
            Mp4MuxerBackend::SystemMediaMuxer,
            FileMuxer::SystemMp4,
        ),
        (
            ContainerFormat::Mp4,
            AAC,
            Mp4MuxerBackend::RustIsomMuxer,
            FileMuxer::RustMp4,
        ),
        (
            ContainerFormat::Mov,
            WAV,
            Mp4MuxerBackend::SystemMediaMuxer,
            FileMuxer::RustMov,
        ),
        // Несжатый звук даёт `.mov` на Rust-муксере, даже если контейнер профиля `.mp4` и выбран системный муксер.
        (
            ContainerFormat::Mp4,
            WAV,
            Mp4MuxerBackend::SystemMediaMuxer,
            FileMuxer::RustMov,
        ),
        (
            ContainerFormat::Mov,
            AAC,
            Mp4MuxerBackend::RustIsomMuxer,
            FileMuxer::RustMov,
        ),
    ];
    for (container, audio, mp4_muxer, expected) in cases {
        assert_eq!(
            FileMuxer::choose(container, audio, mp4_muxer, SystemMuxerAvailability::Available),
            expected,
            "{container:?} {audio:?} {mp4_muxer:?}"
        );
    }
}

#[test]
fn without_a_system_muxer_the_mp4_file_is_built_by_the_app_and_mov_stays_mov() {
    let choose = |container, audio, mp4_muxer| {
        FileMuxer::choose(container, audio, mp4_muxer, SystemMuxerAvailability::Unavailable)
    };
    for mp4_muxer in [Mp4MuxerBackend::SystemMediaMuxer, Mp4MuxerBackend::RustIsomMuxer] {
        assert_eq!(choose(ContainerFormat::Mp4, AAC, mp4_muxer), FileMuxer::RustMp4);
        assert_eq!(choose(ContainerFormat::Mov, AAC, mp4_muxer), FileMuxer::RustMov);
        assert_eq!(choose(ContainerFormat::Mp4, WAV, mp4_muxer), FileMuxer::RustMov);
    }
}

#[test]
fn the_journal_names_and_the_rust_flag_agree_with_the_choice() {
    assert_eq!(FileMuxer::SystemMp4.journal_backend(), MuxerBackend::SystemMp4);
    assert_eq!(FileMuxer::RustMov.journal_backend(), MuxerBackend::RustMov);
    assert_eq!(FileMuxer::RustMp4.journal_backend(), MuxerBackend::RustMp4);
    assert!(!FileMuxer::SystemMp4.is_rust());
    assert!(FileMuxer::RustMov.is_rust() && FileMuxer::RustMp4.is_rust());
}
