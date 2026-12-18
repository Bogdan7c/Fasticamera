//! Образцы строк индекса звука во всех видах для `FORMAT.md`: каждое кодирование, источник и причина дыры.

use raw_series::scene::{AudioFormat, AudioGap, AudioGapCause, AudioLine, AudioTimeSource};
use serde_json::Value;
use shell_contract::audio_capture::{AudioActualBackend, AudioInputSource, AudioSampleEncoding};

/// Строки звука во всех видах: каждое кодирование, источник и причина дыры.
pub fn audio_line_samples(recorded: &[AudioLine]) -> Vec<Value> {
    let mut lines = Vec::new();
    for line in recorded {
        match line {
            AudioLine::Opened { format } => {
                let encodings = every_variant!(AudioSampleEncoding:
                    AudioSampleEncoding::Pcm16Le => AudioSampleEncoding::Pcm16Le,
                    AudioSampleEncoding::Pcm24PackedLe => AudioSampleEncoding::Pcm24PackedLe,
                    AudioSampleEncoding::PcmFloatLe => AudioSampleEncoding::PcmFloatLe,
                );
                let backends = every_variant!(AudioActualBackend:
                    AudioActualBackend::AAudioUnprocessed => AudioActualBackend::AAudioUnprocessed,
                    AudioActualBackend::AudioRecordUnprocessed => AudioActualBackend::AudioRecordUnprocessed,
                    AudioActualBackend::AudioRecordVoiceRecognition => AudioActualBackend::AudioRecordVoiceRecognition,
                    AudioActualBackend::AudioRecordMic => AudioActualBackend::AudioRecordMic,
                    AudioActualBackend::AudioRecordCamcorder => AudioActualBackend::AudioRecordCamcorder,
                );
                let sources = every_variant!(AudioInputSource:
                    AudioInputSource::Auto => AudioInputSource::Auto,
                    AudioInputSource::BuiltIn => AudioInputSource::BuiltIn,
                    AudioInputSource::UsbC => AudioInputSource::UsbC,
                    AudioInputSource::Bluetooth => AudioInputSource::Bluetooth,
                );
                let mut opened = |change: &dyn Fn(&mut AudioFormat)| {
                    let mut format = *format;
                    change(&mut format);
                    lines.push(AudioLine::Opened { format });
                };
                encodings
                    .iter()
                    .for_each(|encoding| opened(&|format| format.encoding = *encoding));
                backends
                    .iter()
                    .for_each(|backend| opened(&|format| format.backend = *backend));
                sources
                    .iter()
                    .for_each(|source| opened(&|format| format.source = *source));
            }
            AudioLine::Block(block) => {
                let time_sources = every_variant!(AudioTimeSource:
                    AudioTimeSource::Platform => AudioTimeSource::Platform,
                    AudioTimeSource::Extrapolated => AudioTimeSource::Extrapolated,
                );
                lines.extend(time_sources.into_iter().map(|time_source| {
                    let mut block = *block;
                    block.time_source = time_source;
                    AudioLine::Block(block)
                }));
            }
            AudioLine::Gap(_) => {
                let causes = every_variant!(AudioGapCause:
                    AudioGapCause::RecorderOverflow => AudioGapCause::RecorderOverflow,
                    AudioGapCause::CaptureFailed { .. } => AudioGapCause::CaptureFailed { message: "отказ".to_owned() },
                );
                lines.extend(causes.into_iter().map(|cause| {
                    AudioLine::Gap(AudioGap {
                        cause,
                        lost_frames: Some(1),
                    })
                }));
            }
        }
    }
    lines
        .iter()
        .map(|line| serde_json::to_value(line).expect("строка звука"))
        .collect()
}
