//! Нейтральный разбор JSON и валидация параметров аудиозахвата (`AudioRoutingController` / `AudioRecordBridge`).

use serde::Deserialize;
use shell_contract::audio_capture::{
    AudioActualBackend, AudioCaptureBackendKind, AudioCaptureError, AudioCaptureSpec, AudioInputSource,
    AudioPlaybackCoexistenceState, AudioRouteInfo, AudioSampleEncoding,
};

pub const SOURCE_CODE_AUTO: i32 = 0;
pub const SOURCE_CODE_BUILTIN: i32 = 1;
pub const SOURCE_CODE_USBC: i32 = 2;
pub const SOURCE_CODE_BLUETOOTH: i32 = 3;

pub const PRESET_MIC: i32 = 1;
pub const PRESET_CAMCORDER: i32 = 5;
pub const PRESET_VOICE_RECOGNITION: i32 = 6;
pub const PRESET_UNPROCESSED: i32 = 9;

pub const ANDROID_ENCODING_PCM_16BIT: i32 = 2;
pub const ANDROID_ENCODING_PCM_FLOAT: i32 = 4;
pub const ANDROID_ENCODING_PCM_24BIT_PACKED: i32 = 21;

pub fn source_to_platform_code(source: AudioInputSource) -> i32 {
    match source {
        AudioInputSource::Auto => SOURCE_CODE_AUTO,
        AudioInputSource::BuiltIn => SOURCE_CODE_BUILTIN,
        AudioInputSource::UsbC => SOURCE_CODE_USBC,
        AudioInputSource::Bluetooth => SOURCE_CODE_BLUETOOTH,
    }
}

pub fn source_from_platform_code(code: i32) -> AudioInputSource {
    match code {
        SOURCE_CODE_BUILTIN => AudioInputSource::BuiltIn,
        SOURCE_CODE_USBC => AudioInputSource::UsbC,
        SOURCE_CODE_BLUETOOTH => AudioInputSource::Bluetooth,
        _ => AudioInputSource::Auto,
    }
}

pub fn android_encoding_to_contract(code: i32) -> AudioSampleEncoding {
    match code {
        ANDROID_ENCODING_PCM_24BIT_PACKED => AudioSampleEncoding::Pcm24PackedLe,
        ANDROID_ENCODING_PCM_FLOAT => AudioSampleEncoding::PcmFloatLe,
        _ => AudioSampleEncoding::Pcm16Le,
    }
}

pub fn android_preset_to_backend(code: i32) -> AudioActualBackend {
    match code {
        PRESET_UNPROCESSED => AudioActualBackend::AudioRecordUnprocessed,
        PRESET_VOICE_RECOGNITION => AudioActualBackend::AudioRecordVoiceRecognition,
        PRESET_CAMCORDER => AudioActualBackend::AudioRecordCamcorder,
        _ => AudioActualBackend::AudioRecordMic,
    }
}

/// Возвращает список пресетов `AudioRecord` в порядке убывания честности для указанного бэкенда.
pub fn audio_record_preset_candidates(backend: AudioCaptureBackendKind) -> &'static [i32] {
    match backend {
        AudioCaptureBackendKind::OwnUnprocessed => &[PRESET_UNPROCESSED, PRESET_VOICE_RECOGNITION, PRESET_MIC],
        AudioCaptureBackendKind::VendorCamcorder => &[PRESET_CAMCORDER],
    }
}

pub fn validate_capture_spec(spec: &AudioCaptureSpec) -> Result<(), AudioCaptureError> {
    if spec.sample_rate_hz == 0 {
        return Err(AudioCaptureError::OpenFailed {
            reason: "частота дискретизации звука должна быть > 0".to_owned(),
        });
    }
    if !matches!(spec.channel_count, 1 | 2) {
        return Err(AudioCaptureError::OpenFailed {
            reason: format!("поддерживается 1 или 2 канала, получено {}", spec.channel_count),
        });
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
struct RawCoexistence {
    a2dp_music_active: bool,
    bluetooth_sco_on: bool,
    audio_mode: i32,
}

#[derive(Debug, Deserialize)]
struct RawRouteJson {
    requested_source: i32,
    actual_source: i32,
    device_id: i32,
    device_name: Option<String>,
    fell_back_to_built_in: bool,
    bluetooth_hfp_warning: bool,
    coexistence: RawCoexistence,
}

pub fn parse_coexistence_json(json: &str) -> Result<AudioPlaybackCoexistenceState, AudioCaptureError> {
    let raw: RawCoexistence = serde_json::from_str(json).map_err(|err| AudioCaptureError::Platform {
        reason: format!("неверный JSON coexistence: {err}"),
    })?;
    Ok(AudioPlaybackCoexistenceState {
        a2dp_music_active: raw.a2dp_music_active,
        bluetooth_sco_on: raw.bluetooth_sco_on,
        audio_mode: raw.audio_mode,
    })
}

pub fn parse_route_json(json: &str, actual_backend: AudioActualBackend) -> Result<AudioRouteInfo, AudioCaptureError> {
    let raw: RawRouteJson = serde_json::from_str(json).map_err(|err| AudioCaptureError::Platform {
        reason: format!("неверный JSON маршрута микрофона: {err}"),
    })?;
    Ok(AudioRouteInfo {
        requested_source: source_from_platform_code(raw.requested_source),
        actual_source: source_from_platform_code(raw.actual_source),
        actual_backend,
        device_id: raw.device_id,
        device_name: raw.device_name,
        fell_back_to_built_in: raw.fell_back_to_built_in,
        bluetooth_hfp_warning: raw.bluetooth_hfp_warning,
        coexistence: AudioPlaybackCoexistenceState {
            a2dp_music_active: raw.coexistence.a2dp_music_active,
            bluetooth_sco_on: raw.coexistence.bluetooth_sco_on,
            audio_mode: raw.coexistence.audio_mode,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fallback_and_bluetooth_warning_flags() {
        let fallback = r#"{
            "requested_source": 2,
            "actual_source": 1,
            "device_id": 20,
            "device_name": "Built-in Mic",
            "fell_back_to_built_in": true,
            "bluetooth_hfp_warning": false,
            "coexistence": { "a2dp_music_active": true, "bluetooth_sco_on": false, "audio_mode": 0 }
        }"#;
        let parsed = parse_route_json(fallback, AudioActualBackend::AAudioUnprocessed).expect("route");
        assert_eq!(parsed.requested_source, AudioInputSource::UsbC);
        assert_eq!(parsed.actual_source, AudioInputSource::BuiltIn);
        assert!(parsed.fell_back_to_built_in);
        assert!(!parsed.bluetooth_hfp_warning);
        assert!(parsed.coexistence.a2dp_music_active);
        assert!(!parsed.coexistence.bluetooth_sco_on);
    }

    #[test]
    fn validates_specs_and_candidates() {
        assert!(validate_capture_spec(&AudioCaptureSpec::default()).is_ok());
        assert!(
            validate_capture_spec(&AudioCaptureSpec {
                sample_rate_hz: 0,
                ..AudioCaptureSpec::default()
            })
            .is_err()
        );
        assert_eq!(
            audio_record_preset_candidates(AudioCaptureBackendKind::OwnUnprocessed),
            &[PRESET_UNPROCESSED, PRESET_VOICE_RECOGNITION, PRESET_MIC]
        );
        assert_eq!(
            audio_record_preset_candidates(AudioCaptureBackendKind::VendorCamcorder),
            &[PRESET_CAMCORDER]
        );
    }
}
