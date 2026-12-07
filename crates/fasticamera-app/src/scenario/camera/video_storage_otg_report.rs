//! Отчёт, конфигурация клипов и автоопределение SAF/USB OTG для сценария `video-storage-otg`.

use serde::Serialize;
use shell_contract::saf_storage::{SafDirectoryProbe, SafStorageService, SafVolumeExpectation};
use video_contract::{
    AacBitrateKbps, AudioDspSettings, AudioFormat, AudioPipelineMode, AudioRecordingConfig, AudioSourceKind,
    BitratePreset, Mp4MuxerBackend, PcmBitDepth, ResolvedVideoProfile, StorageDestination, UriRef, VideoCodec,
    VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest, VideoResolution, resolve_video_profile,
};

use crate::gpu_services::ValidationState;

#[derive(Clone)]
pub(super) struct StorageClipJob {
    pub(super) label: &'static str,
    pub(super) destination_tag: &'static str,
    pub(super) muxer_tag: &'static str,
    pub(super) destination: StorageDestination,
    pub(super) mp4_muxer: Mp4MuxerBackend,
    pub(super) profile: ResolvedVideoProfile,
    pub(super) audio: AudioRecordingConfig,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct StorageClipEntry {
    pub(super) label: &'static str,
    pub(super) destination: &'static str,
    pub(super) muxer: &'static str,
    pub(super) media_uri: Option<String>,
    pub(super) file_path: Option<String>,
    pub(super) space_estimate_ok: bool,
    pub(super) space_free_bytes: u64,
    pub(super) space_remaining_seconds: u64,
    pub(super) encoded_video_frames: u64,
    pub(super) encoded_audio_frames: u64,
    pub(super) cpu_video_frame_copies: u64,
    pub(super) file_size_bytes: u64,
    pub(super) error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct StorageOtgReport {
    pub(super) kind: &'static str,
    pub(super) usb_otg_unavailable_rejected: bool,
    pub(super) usb_otg_persisted_count: usize,
    pub(super) usb_otg_tested: bool,
    pub(super) usb_otg_tree_uri: Option<String>,
    pub(super) usb_otg_label: Option<String>,
    pub(super) usb_otg_status: String,
    pub(super) clips_total: usize,
    pub(super) clips_passed: usize,
    pub(super) clips_failed: usize,
    pub(super) cpu_video_frame_copies: u64,
    pub(super) clips: Vec<StorageClipEntry>,
    pub(super) validation_state: Option<ValidationState>,
    pub(super) validation_errors: u64,
    pub(super) validation_warnings: u64,
    pub(super) violations: Vec<String>,
}

pub(super) fn discover_ready_usb_otg(saf: &dyn SafStorageService) -> (usize, Option<(UriRef, String)>, String) {
    let persisted = saf.list_persisted_trees();
    let count = persisted.len();
    let mut last_status = if count == 0 {
        "no_persisted_saf_trees".to_owned()
    } else {
        "no_ready_removable_usb_tree".to_owned()
    };
    for tree in persisted {
        if !tree.can_write {
            continue;
        }
        match saf.inspect_directory_tree(&tree.tree_uri, SafVolumeExpectation::RemovableUsb) {
            SafDirectoryProbe::Ready {
                label,
                is_removable_usb: true,
                ..
            } => {
                if let Ok(uri_ref) = UriRef::try_from(tree.tree_uri) {
                    return (count, Some((uri_ref, label)), "ready".to_owned());
                }
            }
            SafDirectoryProbe::VolumeDisconnected { reason } => {
                last_status = format!("volume_disconnected:{reason}");
            }
            SafDirectoryProbe::NotDirectory { reason } | SafDirectoryProbe::Unavailable { reason } => {
                last_status = format!("unavailable:{reason}");
            }
            SafDirectoryProbe::PermissionMissing => {
                last_status = "permission_missing".to_owned();
            }
            SafDirectoryProbe::Ready {
                is_removable_usb: false,
                ..
            } => {}
        }
    }
    (count, None, last_status)
}

pub(super) fn build_storage_jobs(usb_tree: Option<&UriRef>) -> Vec<StorageClipJob> {
    let limits = VideoDeviceLimits::oneplus_cph2447();
    let aac_audio = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
        format: AudioFormat::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps256,
        },
        source: AudioSourceKind::BuiltIn,
        dsp: AudioDspSettings::default(),
    };
    let wav24_audio = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
        format: AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        },
        source: AudioSourceKind::BuiltIn,
        dsp: AudioDspSettings::default(),
    };

    let make_profile = |resolution: VideoResolution, audio: AudioRecordingConfig| {
        resolve_video_profile(
            &VideoProfileRequest {
                resolution,
                fps: VideoFps::Fps60,
                codec: VideoCodec::Hevc,
                color: VideoColorProfile::Sdr8Rec709,
                bitrate_preset: BitratePreset::Standard,
                audio_format: audio.format,
                audio_pipeline: audio.pipeline,
                ..VideoProfileRequest::default()
            },
            &limits,
        )
    };

    let mut jobs = vec![
        StorageClipJob {
            label: "dcim_mediastore_system_mp4",
            destination_tag: "dcim_mediastore",
            muxer_tag: "system_media_muxer",
            destination: StorageDestination::DefaultMediaStore,
            mp4_muxer: Mp4MuxerBackend::SystemMediaMuxer,
            profile: make_profile(VideoResolution::P1080, aac_audio),
            audio: aac_audio,
        },
        StorageClipJob {
            label: "rust_isom_mp4_aac",
            destination_tag: "dcim_mediastore",
            muxer_tag: "rust_isom_muxer",
            destination: StorageDestination::DefaultMediaStore,
            mp4_muxer: Mp4MuxerBackend::RustIsomMuxer,
            profile: make_profile(VideoResolution::P1080, aac_audio),
            audio: aac_audio,
        },
    ];

    if let Some(usb_uri) = usb_tree {
        let dest = StorageDestination::UsbOtgSaf(usb_uri.clone());
        jobs.push(StorageClipJob {
            label: "usb_otg_4k60_wav24_mov",
            destination_tag: "usb_otg_saf",
            muxer_tag: "quicktime_mov_muxer",
            destination: dest.clone(),
            mp4_muxer: Mp4MuxerBackend::SystemMediaMuxer,
            profile: make_profile(VideoResolution::Uhd4K, wav24_audio),
            audio: wav24_audio,
        });
        jobs.push(StorageClipJob {
            label: "usb_otg_4k60_system_mp4",
            destination_tag: "usb_otg_saf",
            muxer_tag: "system_media_muxer",
            destination: dest.clone(),
            mp4_muxer: Mp4MuxerBackend::SystemMediaMuxer,
            profile: make_profile(VideoResolution::Uhd4K, aac_audio),
            audio: aac_audio,
        });
        jobs.push(StorageClipJob {
            label: "usb_otg_4k60_rust_mp4",
            destination_tag: "usb_otg_saf",
            muxer_tag: "rust_isom_muxer",
            destination: dest,
            mp4_muxer: Mp4MuxerBackend::RustIsomMuxer,
            profile: make_profile(VideoResolution::Uhd4K, aac_audio),
            audio: aac_audio,
        });
    }

    jobs
}
