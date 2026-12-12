//! Сквозные хост-тесты сессии 05: SAF/USB OTG префлайт, бюджет места A1 + авто-стоп,
//! аварийный выход при обрыве USB (`EIO`/`ENODEV` < 200 мс) и переключатель муксера `.mp4` (`VD22`).

use std::io::{self, Seek, SeekFrom, Write};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use fasticamera::video_recording::ProductVideoRecorder;
use fasticamera::video_recording::VideoStopOutcome;
use fasticamera::video_recording::mov_session::{MovActiveEncoder, MovSessionParams, RustMuxAudioKind};
use fasticamera::viewfinder_control::RenderControl;
use render_loop::viewfinder::VideoProbeChainMode;
use shell_contract::commands::ShellCommands;
use shell_contract::haptics::HapticsService;
use shell_contract::saf_storage::{SafDirectoryProbe, SafStorageService};
use shell_contract::still_media::ShutterSoundService;
use shell_contract::thermal::ThermalStatus;
use shell_contract::video_recorder::{VideoAudioTrackSpec, VideoOutputTarget, VideoRecorderService};
use video_contract::{
    AacBitrateKbps, AudioDspSettings, AudioFormat, AudioPipelineMode, AudioRecordingConfig, AudioSourceKind,
    BitratePreset, ContainerFormat, LowSpaceWarningThreshold, Mp4MuxerBackend, PcmBitDepth, RecordingState,
    StorageDestination, UriRef, VideoCodec, VideoColorProfile, VideoDeviceLimits, VideoFps, VideoProfileRequest,
    VideoResolution, VideoStopReason, resolve_video_profile,
};
use video_output::{
    ActiveVideoEncoder, ClockPort, CoordinatorAction, EncoderHealth, SeekableFdWriter, VideoEncoderPortError,
};

use super::fakes::{FakeClock, FakeRender, FakeShellPlatform};
use super::storage_fakes::{
    DualMuxFakeRecorderService, FakeSafStorageService, FakeSimpleAudioCapture, RustMuxFakeSession, TEST_CUSTOM_SAF_URI,
    TEST_USB_TREE_URI, TempCleanup, generate_hevc_and_aac, next_tmp_seq,
};

#[test]
fn usb_otg_and_custom_saf_rejection_blocks_sound_guard_and_encoder_open() {
    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let saf = Arc::new(FakeSafStorageService::new(SafDirectoryProbe::VolumeDisconnected {
        reason: "флешка извлечена".to_owned(),
    }));
    let out_tmp = std::env::temp_dir().join(format!("fasticamera_s05_unused_{}.mov", std::process::id()));
    let _cleanup = TempCleanup(vec![out_tmp.clone()]);
    let rec = Arc::new(DualMuxFakeRecorderService::new(Arc::clone(&saf), out_tmp));

    let mut recorder = ProductVideoRecorder::new(
        Arc::clone(&rec) as Arc<dyn VideoRecorderService>,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        clock,
    )
    .with_saf_storage(Arc::clone(&saf) as Arc<dyn SafStorageService>);

    let profile = resolve_video_profile(&VideoProfileRequest::default(), &VideoDeviceLimits::oneplus_cph2447());
    let usb_dest = StorageDestination::UsbOtgSaf(UriRef::try_from(TEST_USB_TREE_URI.to_owned()).unwrap());

    // 1) Отключённая флешка: ни звук старта, ни кодер, ни guard не запускаются.
    let err = recorder
        .start_with_mp4_muxer(
            &profile,
            usb_dest.clone(),
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::SystemMediaMuxer,
            None,
        )
        .unwrap_err();
    assert!(!err.is_empty());
    assert_eq!(
        recorder.recording_state(),
        RecordingState::Failed(VideoStopReason::UsbOtgDisconnected)
    );
    assert!(rec.opened_specs.lock().unwrap().is_empty());
    assert!(
        platform.events().is_empty(),
        "не должно быть start/sound/fg: {:?}",
        platform.events()
    );
    assert!(saf.inspect_calls.load(Ordering::SeqCst) >= 1);

    // 2) Отсутствие разрешения SAF тоже даёт UsbOtgDisconnected без открытия кодера.
    recorder.reset_to_idle().unwrap();
    saf.set_probe(SafDirectoryProbe::PermissionMissing);
    let _ = recorder
        .start_with_mp4_muxer(
            &profile,
            usb_dest.clone(),
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::SystemMediaMuxer,
            None,
        )
        .unwrap_err();
    assert_eq!(
        recorder.recording_state(),
        RecordingState::Failed(VideoStopReason::UsbOtgDisconnected)
    );
    assert!(rec.opened_specs.lock().unwrap().is_empty());
    assert!(platform.events().is_empty());

    // 3) Недоступная обычная SAF-папка тоже отклоняется до старта.
    recorder.reset_to_idle().unwrap();
    saf.set_probe(SafDirectoryProbe::NotDirectory {
        reason: "каталог удалён".to_owned(),
    });
    let _ = recorder
        .start_with_mp4_muxer(
            &profile,
            StorageDestination::CustomSafFolder(UriRef::try_from(TEST_CUSTOM_SAF_URI.to_owned()).unwrap()),
            LowSpaceWarningThreshold::Gb5,
            0,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::SystemMediaMuxer,
            None,
        )
        .unwrap_err();
    assert!(rec.opened_specs.lock().unwrap().is_empty());
    assert!(platform.events().is_empty());

    // 4) После возвращения USB-тома запись открывает SafTree с is_removable_usb=true и успешно завершается.
    recorder.reset_to_idle().unwrap();
    saf.set_probe(SafDirectoryProbe::Ready {
        label: "SANDISK_USB".to_owned(),
        is_removable_usb: true,
        free_bytes: 16 * 1024 * 1024 * 1024,
        total_bytes: 32 * 1024 * 1024 * 1024,
    });
    recorder
        .start_with_mp4_muxer(
            &profile,
            usb_dest,
            LowSpaceWarningThreshold::Gb5,
            90,
            AudioRecordingConfig::default(),
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::SystemMediaMuxer,
            None,
        )
        .unwrap();
    let opened = rec.opened_specs.lock().unwrap();
    assert_eq!(opened.len(), 1);
    assert!(matches!(
        &opened[0].target,
        VideoOutputTarget::SafTree {
            tree_uri,
            is_removable_usb: true,
            ..
        } if tree_uri == TEST_USB_TREE_URI
    ));
    drop(opened);
    let outcome = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, render.as_ref(), Duration::from_secs(2))
        .unwrap();
    assert!(matches!(outcome, VideoStopOutcome::Saved(_)));
}

#[test]
fn space_budget_and_a1_reserve_trigger_clean_moov_finalization() {
    let media = generate_hevc_and_aac();
    let seq = next_tmp_seq();
    let mov_path = std::env::temp_dir().join(format!("fasticamera_s05_full_{}_{seq}.mov", std::process::id()));
    let _cleanup = TempCleanup(vec![mov_path.clone()]);

    let platform = Arc::new(FakeShellPlatform::new(2_500_000_000));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let saf = Arc::new(FakeSafStorageService::new(SafDirectoryProbe::Ready {
        label: "USB_SAN".to_owned(),
        is_removable_usb: true,
        free_bytes: 2_500_000_000,
        total_bytes: 32_000_000_000,
    }));
    let mut service = DualMuxFakeRecorderService::new(Arc::clone(&saf), mov_path.clone());
    service.video_csd = media.video_csd;
    service.video_frames = media.video_frames;
    let rec = Arc::new(service);

    let mut recorder = ProductVideoRecorder::new(
        rec,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_saf_storage(Arc::clone(&saf) as Arc<dyn SafStorageService>)
    .with_audio_capture(Arc::new(FakeSimpleAudioCapture {
        origin_boottime_ns: 1_000_000_000,
    }));

    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            bitrate_preset: BitratePreset::Standard,
            audio_format: AudioFormat::WavLpcm {
                bits: PcmBitDepth::Bits24,
            },
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    let audio_cfg = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
        format: AudioFormat::WavLpcm {
            bits: PcmBitDepth::Bits24,
        },
        source: AudioSourceKind::BuiltIn,
        dsp: AudioDspSettings::default(),
    };
    recorder
        .start_with_mp4_muxer(
            &profile,
            StorageDestination::UsbOtgSaf(UriRef::try_from(TEST_USB_TREE_URI.to_owned()).unwrap()),
            LowSpaceWarningThreshold::Gb5,
            0,
            audio_cfg,
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::SystemMediaMuxer,
            None,
        )
        .unwrap();

    std::thread::sleep(Duration::from_millis(80));
    let estimate = recorder
        .space_estimate()
        .expect("space_estimate должен быть доступен при записи");
    assert!(estimate.free_bytes >= 2_400_000_000);
    assert!(estimate.remaining_seconds > 10);

    // Опускаем свободное место ниже резерва A1 (1 GiB) и тикаем через 1.2 с (интервал опроса >= 1 с).
    saf.set_probe(SafDirectoryProbe::Ready {
        label: "USB_SAN".to_owned(),
        is_removable_usb: true,
        free_bytes: 950 * 1024 * 1024,
        total_bytes: 32_000_000_000,
    });
    clock.advance_ms(1_200);
    let action = recorder.poll_tick(ThermalStatus::None, None);
    assert_eq!(
        action,
        CoordinatorAction::NeedFinalize(VideoStopReason::StorageFullHardStop),
        "достижение резерва A1 обязано инициировать чистый стоп"
    );

    let outcome = recorder
        .stop_and_finalize(
            VideoStopReason::StorageFullHardStop,
            render.as_ref(),
            Duration::from_secs(5),
        )
        .unwrap();
    let saved = match outcome {
        VideoStopOutcome::SavedWithReason { saved, reason } => {
            assert_eq!(reason, VideoStopReason::StorageFullHardStop);
            saved
        }
        other => panic!("ожидался SavedWithReason(StorageFullHardStop), получено {other:?}"),
    };
    assert!(saved.telemetry.encoded_video_frames >= 6);
    assert!(std::fs::metadata(&mov_path).unwrap().len() > 0);

    let probe = Command::new("/usr/bin/ffprobe")
        .args(["-v", "error", "-show_streams", "-of", "json"])
        .arg(&mov_path)
        .output()
        .unwrap();
    assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));
    let dec = Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&mov_path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(dec.status.success(), "{}", String::from_utf8_lossy(&dec.stderr));
}

#[test]
fn midstream_eio_and_enodev_disconnect_aborts_mux_worker_under_200ms() {
    struct FailingWriter {
        errno: i32,
        bytes_written_before_fail: u64,
        fail_after_bytes: u64,
        written: Vec<u8>,
    }

    impl Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.written.extend_from_slice(buf);
            self.bytes_written_before_fail = self.bytes_written_before_fail.saturating_add(buf.len() as u64);
            if self.bytes_written_before_fail > self.fail_after_bytes {
                return Err(io::Error::from_raw_os_error(self.errno));
            }
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.bytes_written_before_fail > self.fail_after_bytes {
                return Err(io::Error::from_raw_os_error(self.errno));
            }
            Ok(())
        }
    }

    impl Seek for FailingWriter {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let new_pos = match pos {
                SeekFrom::Start(p) => p,
                SeekFrom::Current(d) => (self.written.len() as i64 + d).max(0) as u64,
                SeekFrom::End(d) => (self.written.len() as i64 + d).max(0) as u64,
            };
            Ok(new_pos)
        }
    }

    let media = generate_hevc_and_aac();
    for errno in [libc::EIO, libc::ENODEV] {
        let seq = next_tmp_seq();
        let dummy_path = std::env::temp_dir().join(format!("fasticamera_s05_io_{errno}_{seq}.mov"));
        let _cleanup = TempCleanup(vec![dummy_path.clone()]);
        let session = RustMuxFakeSession::new(
            dummy_path.clone(),
            media.video_csd.clone(),
            media.video_frames.clone(),
            None,
            vec![],
        );
        let writer = SeekableFdWriter::with_capacity(
            64,
            FailingWriter {
                errno,
                bytes_written_before_fail: 0,
                fail_after_bytes: 96,
                written: Vec::new(),
            },
        );
        let encoder = MovActiveEncoder::start_with_writer(
            Box::new(session),
            writer,
            MovSessionParams {
                container: ContainerFormat::Mov,
                target: VideoOutputTarget::SafTree {
                    tree_uri: TEST_USB_TREE_URI.to_owned(),
                    display_name: "disconnect.mov".to_owned(),
                    mime_type: "video/quicktime".to_owned(),
                    is_removable_usb: true,
                },
                codec: VideoCodec::Hevc,
                width: 128,
                height: 96,
                fps: 30,
                orientation_hint_degrees: 0,
                color: VideoColorProfile::Sdr8Rec709,
                hdr_peak_nits: 1000,
                sample_rate_hz: 48_000,
                channel_count: 2,
                audio_kind: RustMuxAudioKind::None,
                packet_journal: fasticamera::flight_recorder::MuxPacketJournal::disabled(),
            },
            None,
            Arc::new(Mutex::new(None)),
        )
        .unwrap();

        let started = Instant::now();
        let mut saw_disconnect = false;
        while started.elapsed() < Duration::from_millis(200) {
            if matches!(encoder.poll_health(), EncoderHealth::UsbDisconnected) {
                saw_disconnect = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            saw_disconnect,
            "errno={errno}: рабочий поток муксера должен перейти в UsbDisconnected менее чем за 200 мс"
        );
        let finish_started = Instant::now();
        let err = Box::new(encoder).finish(Duration::from_secs(2)).unwrap_err();
        assert!(finish_started.elapsed() < Duration::from_millis(200));
        assert!(
            matches!(err, VideoEncoderPortError::UsbDisconnected),
            "ожидался UsbDisconnected, получено {err:?}"
        );
    }
}

#[test]
fn runtime_mp4_muxer_switch_routes_system_and_rust_isom_with_aac_lc_verified_by_ffprobe() {
    let media = generate_hevc_and_aac();
    let seq = next_tmp_seq();
    let mp4_path = std::env::temp_dir().join(format!("fasticamera_s05_rust_{}_{seq}.mp4", std::process::id()));
    let _cleanup = TempCleanup(vec![mp4_path.clone()]);

    let platform = Arc::new(FakeShellPlatform::new(20 * 1024 * 1024 * 1024));
    let render = Arc::new(FakeRender::new(Arc::clone(&platform)));
    let clock = Arc::new(FakeClock::new(1_000_000_000));
    let saf = Arc::new(FakeSafStorageService::new(SafDirectoryProbe::Ready {
        label: "DCIM".to_owned(),
        is_removable_usb: false,
        free_bytes: 20 * 1024 * 1024 * 1024,
        total_bytes: 64 * 1024 * 1024 * 1024,
    }));
    let mut service = DualMuxFakeRecorderService::new(Arc::clone(&saf), mp4_path.clone());
    service.video_csd = media.video_csd;
    service.video_frames = media.video_frames;
    service.aac_csd = Some(media.aac_csd);
    service.aac_frames = media.aac_frames;
    let rec = Arc::new(service);

    let audio_capture = Arc::new(FakeSimpleAudioCapture {
        origin_boottime_ns: 1_000_000_000,
    });

    let mut recorder = ProductVideoRecorder::new(
        Arc::clone(&rec) as Arc<dyn VideoRecorderService>,
        Arc::clone(&platform) as Arc<dyn ShellCommands>,
        Arc::clone(&platform) as Arc<dyn HapticsService>,
        Arc::clone(&platform) as Arc<dyn ShutterSoundService>,
        Arc::clone(&render) as Arc<dyn RenderControl>,
        Arc::clone(&clock) as Arc<dyn ClockPort>,
    )
    .with_saf_storage(saf)
    .with_audio_capture(audio_capture);

    let profile = resolve_video_profile(
        &VideoProfileRequest {
            resolution: VideoResolution::P1080,
            fps: VideoFps::Fps30,
            codec: VideoCodec::Hevc,
            color: VideoColorProfile::Sdr8Rec709,
            bitrate_preset: BitratePreset::Standard,
            ..VideoProfileRequest::default()
        },
        &VideoDeviceLimits::oneplus_cph2447(),
    );
    let audio_cfg = AudioRecordingConfig {
        pipeline: AudioPipelineMode::OwnDsp,
        format: AudioFormat::Aac {
            bitrate_kbps: AacBitrateKbps::Kbps192,
        },
        source: AudioSourceKind::BuiltIn,
        dsp: AudioDspSettings::default(),
    };

    // 1) SystemMediaMuxer -> отправляет AacExternalPcm системному MediaMuxer.
    recorder
        .start_with_mp4_muxer(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            0,
            audio_cfg,
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::SystemMediaMuxer,
            None,
        )
        .unwrap();
    let _ = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, render.as_ref(), Duration::from_secs(2))
        .unwrap();
    assert!(matches!(
        rec.opened_specs.lock().unwrap()[0].audio,
        VideoAudioTrackSpec::AacExternalPcm { .. }
    ));

    // 2) RustIsomMuxer -> переключается на ExternalRustMp4Aac и собирает полноценный .mp4 с AAC-LC.
    recorder.reset_to_idle().unwrap();
    recorder
        .start_with_mp4_muxer(
            &profile,
            StorageDestination::DefaultMediaStore,
            LowSpaceWarningThreshold::Gb5,
            90,
            audio_cfg,
            VideoProbeChainMode::UnifiedVideoIsp,
            Mp4MuxerBackend::RustIsomMuxer,
            Some(VideoOutputTarget::FilePath {
                path: mp4_path.to_string_lossy().into_owned(),
            }),
        )
        .unwrap();
    assert!(matches!(
        rec.opened_specs.lock().unwrap()[1].audio,
        VideoAudioTrackSpec::ExternalRustMp4Aac { .. }
    ));
    std::thread::sleep(Duration::from_millis(80));
    let outcome = recorder
        .stop_and_finalize(VideoStopReason::UserStopped, render.as_ref(), Duration::from_secs(5))
        .unwrap();
    let VideoStopOutcome::Saved(saved) = outcome else {
        panic!("ожидался Saved, получено {outcome:?}");
    };
    assert!(saved.telemetry.encoded_video_frames >= 6);
    assert!(std::fs::metadata(&mp4_path).unwrap().len() > 0);

    let probe = Command::new("/usr/bin/ffprobe")
        .args(["-v", "error", "-show_format", "-show_streams", "-of", "json"])
        .arg(&mp4_path)
        .output()
        .unwrap();
    assert!(probe.status.success(), "{}", String::from_utf8_lossy(&probe.stderr));
    let json: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    let streams = json["streams"].as_array().unwrap();
    assert!(streams.iter().any(|s| s["codec_name"] == "hevc"));
    assert!(streams.iter().any(|s| s["codec_name"] == "aac"));

    let dec = Command::new("/usr/bin/ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&mp4_path)
        .args(["-f", "null", "-"])
        .output()
        .unwrap();
    assert!(dec.status.success(), "{}", String::from_utf8_lossy(&dec.stderr));
}
