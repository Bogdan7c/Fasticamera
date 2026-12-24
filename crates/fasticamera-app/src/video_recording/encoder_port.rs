//! Адаптеры портов `video-output` (`ShellLifecycleGuard`, `ShellVideoEncoderPort`).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::packet_journaling::{packet_journaling_level, platform_backend};
use audio_engine::PcmSampleFormat;
use frame_journal::record::{EventRecord, StaticLabel};
use shell_contract::audio_capture::AudioCaptureService;
use shell_contract::haptics::{HapticRecordingMode, HapticsService};
use shell_contract::saf_storage::{SafDirectoryProbe, SafStorageService, SafVolumeExpectation};
use shell_contract::surface::NativeSurface;
use shell_contract::video_recorder::{
    ForegroundMicUsage, PacketJournaling, RecordingOutput, SystemMuxerAvailability, VideoAudioTrackSpec,
    VideoCodecKind, VideoOutputTarget, VideoPauseUpdate, VideoRecorderColor, VideoRecorderFailure,
    VideoRecorderRuntimeState, VideoRecorderService, VideoRecorderSession, VideoRecorderSpec,
};
use video_contract::{
    AudioChannelLayout, AudioDspSettings, AudioFormat, AudioLevelSnapshot, AudioRouteStatus, ContainerFormat,
    Mp4MuxerBackend, PcmBitDepth, StorageDestination, VideoCodec, VideoColorProfile,
};
use video_output::{
    ActiveVideoEncoder, AudioGuardMode, EncoderHealth, EncoderPauseState, LifecycleGuardPort, StoragePortError,
    StoragePreflightReport, VideoEncoderPort, VideoEncoderPortError, VideoSessionOpenRequest,
};

use super::audio_pipeline::{
    AudioClockOffsets, AudioLiveControl, AudioPipelineHandle, AudioPipelineSummary, AudioProcessedSink,
};
use super::mov_session::{MovActiveEncoder, MovSessionParams, RustMuxAudioKind};
use super::muxer_choice::FileMuxer;
use crate::flight_recorder::RecordingJournal;

const AUDIO_START_MUTE_MS: u32 = 250;
pub(super) const DEFAULT_HDR_PEAK_NITS: u16 = 1000;
/// Калибровка сдвига `OwnDsp` (`AAudio UNPROCESSED + PERFORMANCE_MODE_NONE`), нс.
const DEFAULT_OWN_DSP_CLOCK_OFFSET_NS: i64 = 0;
/// Калибровка сдвига `Vendor` (`AudioRecord CAMCORDER`) по замерам 4 хлопков на OnePlus 11 (`CPH2447`):
/// общий лаг `+115.5 мс` складывался из `+33.3 мс` заполнения AAC-кодера (компенсируется в муксере)
/// и `+82.2 мс` конвейера шумодава/АРУ Qualcomm в `AudioRecord(CAMCORDER)`.
const DEFAULT_VENDOR_CLOCK_OFFSET_NS: i64 = -82_000_000;

/// Адаптер платформенного `ForegroundService` и тихой хаптики для `video-output`.
///
/// Экраном он НЕ распоряжается (sim-04d). «Не гасить экран» держит один владелец — поток рендера, пока идёт показ.
/// Раньше конец записи снимал этот признак, а рендер повторяет команду только при смене своего желания: после
/// стопа видео видоискатель гас по системному тайм-ауту прямо в руках.
pub struct ShellLifecycleGuard {
    recorder: Arc<dyn VideoRecorderService>,
    haptics: Arc<dyn HapticsService>,
}

impl ShellLifecycleGuard {
    pub fn new(recorder: Arc<dyn VideoRecorderService>, haptics: Arc<dyn HapticsService>) -> Self {
        Self { recorder, haptics }
    }
}

impl LifecycleGuardPort for ShellLifecycleGuard {
    fn begin_recording_guard(&self, audio: AudioGuardMode) {
        let mic = match audio {
            AudioGuardMode::WithMicrophone => ForegroundMicUsage::CameraAndMicrophone,
            AudioGuardMode::CameraOnly => ForegroundMicUsage::CameraOnly,
        };
        let _ = self.recorder.start_foreground_service(mic);
        self.haptics.set_recording_mode(HapticRecordingMode::RecordingActive);
    }

    fn end_recording_guard(&self) {
        self.haptics.set_recording_mode(HapticRecordingMode::Normal);
        let _ = self.recorder.stop_foreground_service();
    }
}

/// Адаптер [`VideoRecorderService`] и [`AudioCaptureService`] к нейтральному порту [`VideoEncoderPort`].
pub struct ShellVideoEncoderPort {
    service: Arc<dyn VideoRecorderService>,
    saf_storage: Arc<Mutex<Option<Arc<dyn SafStorageService>>>>,
    audio_capture: Arc<Mutex<Option<Arc<dyn AudioCaptureService>>>>,
    override_target: Arc<Mutex<Option<VideoOutputTarget>>>,
    audio_clock_offsets: Arc<Mutex<AudioClockOffsets>>,
    active_route_status: Arc<Mutex<Option<AudioRouteStatus>>>,
    active_live_control: Arc<Mutex<Option<AudioLiveControl>>>,
    last_audio_summary: Arc<Mutex<Option<AudioPipelineSummary>>>,
    /// Журнал записи («чёрный ящик»): порт берёт у него журнал пакетов для сессии записи файла.
    journal: Mutex<RecordingJournal>,
}

impl ShellVideoEncoderPort {
    pub fn new(service: Arc<dyn VideoRecorderService>) -> Self {
        Self {
            service,
            saf_storage: Arc::new(Mutex::new(None)),
            audio_capture: Arc::new(Mutex::new(None)),
            override_target: Arc::new(Mutex::new(None)),
            audio_clock_offsets: Arc::new(Mutex::new(AudioClockOffsets {
                own_dsp_ns: DEFAULT_OWN_DSP_CLOCK_OFFSET_NS,
                vendor_ns: DEFAULT_VENDOR_CLOCK_OFFSET_NS,
            })),
            active_route_status: Arc::new(Mutex::new(None)),
            active_live_control: Arc::new(Mutex::new(None)),
            last_audio_summary: Arc::new(Mutex::new(None)),
            journal: Mutex::new(RecordingJournal::off()),
        }
    }

    /// Подключает журнал записи («чёрный ящик»). По умолчанию журнала нет.
    pub fn set_journal(&self, journal: RecordingJournal) {
        *self.journal.lock().unwrap_or_else(PoisonError::into_inner) = journal;
    }

    /// Есть ли у платформы системный муксер.
    pub(super) fn system_muxer(&self) -> SystemMuxerAvailability {
        self.service.system_muxer()
    }

    /// Какой муксер напишет файл. Одно решение для открытия кодера и для заголовка журнала «чёрный ящик»: есть ли
    /// системный муксер, знает только служба записи платформы.
    pub(super) fn file_muxer(
        &self,
        container: ContainerFormat,
        audio_format: AudioFormat,
        mp4_muxer: Mp4MuxerBackend,
    ) -> FileMuxer {
        FileMuxer::choose(container, audio_format, mp4_muxer, self.system_muxer())
    }

    /// Что писать в журнал о пакетах в записи, которая открывается СЕЙЧАС (E25). Платформа получает решение готовым.
    fn packet_journaling_level(&self, file_muxer: FileMuxer) -> PacketJournaling {
        let journal = self.journal.lock().unwrap_or_else(PoisonError::into_inner);
        packet_journaling_level(&journal, file_muxer.journal_backend())
    }

    /// Подключает сервис проверки SAF-папок и внешнего USB OTG.
    pub fn set_saf_storage(&self, saf_storage: Option<Arc<dyn SafStorageService>>) {
        *self.saf_storage.lock().unwrap_or_else(PoisonError::into_inner) = saf_storage;
    }

    /// Подключает платформенный сервис захвата звука (`AAudio UNPROCESSED` / `AudioRecord CAMCORDER`).
    pub fn set_audio_capture(&self, audio_capture: Option<Arc<dyn AudioCaptureService>>) {
        *self.audio_capture.lock().unwrap_or_else(PoisonError::into_inner) = audio_capture;
    }

    /// Настраивает калибровочный сдвиг часов для `(OwnDsp, Vendor)` в нс.
    pub fn set_audio_clock_offsets_ns(&self, own_dsp_offset_ns: i64, vendor_offset_ns: i64) {
        *self.audio_clock_offsets.lock().unwrap_or_else(PoisonError::into_inner) = AudioClockOffsets {
            own_dsp_ns: own_dsp_offset_ns,
            vendor_ns: vendor_offset_ns,
        };
    }

    /// Переопределяет цель файла для следующей записи (например, прямой `.mp4`/`.mov` в сценарии).
    pub fn set_next_target_override(&self, target: Option<VideoOutputTarget>) {
        *self.override_target.lock().unwrap_or_else(PoisonError::into_inner) = target;
    }

    pub fn audio_route_status(&self) -> Option<AudioRouteStatus> {
        self.active_route_status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn audio_level_snapshot(&self) -> AudioLevelSnapshot {
        self.active_live_control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map_or(AudioLevelSnapshot::SILENCE, AudioLiveControl::level_snapshot)
    }

    pub fn update_dsp_live(&self, dsp: AudioDspSettings) {
        if let Some(ctrl) = self
            .active_live_control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            ctrl.update_dsp_live(dsp.gain_db, dsp.wind_hpf, dsp.limiter);
        }
    }

    pub fn last_audio_summary(&self) -> Option<AudioPipelineSummary> {
        self.last_audio_summary
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(super) fn default_target_for(
        destination: &StorageDestination,
        container: ContainerFormat,
    ) -> VideoOutputTarget {
        let mime_type = container.mime_type();
        match destination {
            StorageDestination::DefaultMediaStore => VideoOutputTarget::MediaStore {
                display_name: default_video_display_name(container),
                relative_path: "DCIM/Camera".to_owned(),
                mime_type: mime_type.to_owned(),
            },
            StorageDestination::CustomSafFolder(uri) => VideoOutputTarget::SafTree {
                tree_uri: uri.as_str().to_owned(),
                display_name: default_video_display_name(container),
                mime_type: mime_type.to_owned(),
                is_removable_usb: false,
            },
            StorageDestination::UsbOtgSaf(uri) => VideoOutputTarget::SafTree {
                tree_uri: uri.as_str().to_owned(),
                display_name: default_video_display_name(container),
                mime_type: mime_type.to_owned(),
                is_removable_usb: true,
            },
        }
    }

    fn target_for(&self, destination: &StorageDestination, container: ContainerFormat) -> VideoOutputTarget {
        let overridden = self
            .override_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        overridden.unwrap_or_else(|| Self::default_target_for(destination, container))
    }

    fn clock_offsets(&self) -> AudioClockOffsets {
        *self.audio_clock_offsets.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl VideoEncoderPort for ShellVideoEncoderPort {
    fn available_space_bytes(&self, destination: &StorageDestination) -> Result<u64, StoragePortError> {
        let target = self.target_for(destination, ContainerFormat::Mp4);
        self.service.available_space_bytes(&target).map_err(|err| match err {
            VideoRecorderFailure::UsbDisconnected { .. } => StoragePortError::UsbDisconnected,
            VideoRecorderFailure::SafFolderUnavailable { reason } => {
                StoragePortError::CustomFolderUnavailable { reason }
            }
            other => StoragePortError::Unavailable {
                reason: other.to_string(),
            },
        })
    }

    fn preflight_storage(&self, destination: &StorageDestination) -> Result<StoragePreflightReport, StoragePortError> {
        let overridden = self
            .override_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some();
        if !overridden && let Some(saf) = self.saf_storage.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            match destination {
                StorageDestination::CustomSafFolder(uri) => {
                    return match saf.inspect_directory_tree(uri.as_str(), SafVolumeExpectation::AnyDirectory) {
                        SafDirectoryProbe::Ready {
                            label,
                            is_removable_usb,
                            free_bytes,
                            total_bytes,
                        } => Ok(StoragePreflightReport {
                            free_bytes,
                            total_bytes,
                            label,
                            is_removable_usb,
                        }),
                        SafDirectoryProbe::VolumeDisconnected { reason } => {
                            Err(StoragePortError::CustomFolderUnavailable { reason })
                        }
                        SafDirectoryProbe::PermissionMissing => Err(StoragePortError::CustomFolderUnavailable {
                            reason: "нет разрешения SAF на выбранную папку".to_owned(),
                        }),
                        SafDirectoryProbe::NotDirectory { reason } | SafDirectoryProbe::Unavailable { reason } => {
                            Err(StoragePortError::CustomFolderUnavailable { reason })
                        }
                    };
                }
                StorageDestination::UsbOtgSaf(uri) => {
                    return match saf.inspect_directory_tree(uri.as_str(), SafVolumeExpectation::RemovableUsb) {
                        SafDirectoryProbe::Ready {
                            label,
                            free_bytes,
                            total_bytes,
                            ..
                        } => Ok(StoragePreflightReport {
                            free_bytes,
                            total_bytes,
                            label,
                            is_removable_usb: true,
                        }),
                        SafDirectoryProbe::VolumeDisconnected { .. } | SafDirectoryProbe::PermissionMissing => {
                            Err(StoragePortError::UsbDisconnected)
                        }
                        SafDirectoryProbe::NotDirectory { reason } | SafDirectoryProbe::Unavailable { reason } => {
                            Err(StoragePortError::CustomFolderUnavailable { reason })
                        }
                    };
                }
                StorageDestination::DefaultMediaStore => {}
            }
        }
        let free_bytes = self.available_space_bytes(destination)?;
        let (label, is_removable_usb) = match destination {
            StorageDestination::DefaultMediaStore => ("DCIM/Camera".to_owned(), false),
            StorageDestination::CustomSafFolder(_) => ("SAF Folder".to_owned(), false),
            StorageDestination::UsbOtgSaf(_) => ("USB OTG".to_owned(), true),
        };
        Ok(StoragePreflightReport {
            free_bytes,
            total_bytes: 0,
            label,
            is_removable_usb,
        })
    }

    fn open(&self, request: &VideoSessionOpenRequest) -> Result<Box<dyn ActiveVideoEncoder>, VideoEncoderPortError> {
        let overridden = self
            .override_target
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        let target = overridden.unwrap_or_else(|| Self::default_target_for(&request.destination, request.container));
        let (width, height) = request.resolution.dimensions();
        let codec = match request.codec {
            VideoCodec::H264 => VideoCodecKind::H264,
            VideoCodec::Hevc => VideoCodecKind::Hevc,
        };
        let color = match request.color {
            VideoColorProfile::Sdr8Rec709 => VideoRecorderColor::Sdr8Bt709,
            VideoColorProfile::Hdr10Hlg => VideoRecorderColor::Hdr10Hlg,
            VideoColorProfile::Hdr10Pq => VideoRecorderColor::Hdr10Pq {
                nominal_peak_nits: DEFAULT_HDR_PEAK_NITS,
            },
            VideoColorProfile::LogAcescct => VideoRecorderColor::LogAcescct,
        };

        let audio_capture = self
            .audio_capture
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        *self.active_route_status.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.active_live_control.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *self.last_audio_summary.lock().unwrap_or_else(PoisonError::into_inner) = None;

        let channel_count = match request.audio.dsp.channels {
            AudioChannelLayout::Mono => 1_u16,
            AudioChannelLayout::Stereo => 2_u16,
        };
        // То же решение берёт заголовок журнала «чёрный ящик»: порт и журнал не расходятся.
        let file_muxer = self.file_muxer(request.container, request.audio.format, request.mp4_muxer);
        let is_mov = file_muxer == FileMuxer::RustMov;
        let use_rust_mp4 = file_muxer == FileMuxer::RustMp4;
        let use_rust_muxer = file_muxer.is_rust();

        let aac_bitrate_bps = match request.audio.format {
            AudioFormat::Aac { bitrate_kbps } => bitrate_kbps.as_bps(),
            AudioFormat::WavLpcm { .. } => 256_000,
        };

        let audio_spec = if !request.records_audio {
            if use_rust_muxer {
                VideoAudioTrackSpec::ExternalMovLpcm {
                    sample_rate_hz: 48_000,
                    channel_count,
                    bits_per_sample: 24,
                }
            } else {
                VideoAudioTrackSpec::Disabled
            }
        } else if is_mov {
            let bits = match request.audio.format {
                AudioFormat::WavLpcm { bits } => bits.bits(),
                AudioFormat::Aac { .. } => 24,
            };
            VideoAudioTrackSpec::ExternalMovLpcm {
                sample_rate_hz: 48_000,
                channel_count,
                bits_per_sample: bits,
            }
        } else if use_rust_mp4 {
            VideoAudioTrackSpec::ExternalRustMp4Aac {
                sample_rate_hz: 48_000,
                channel_count,
                bitrate_bps: aac_bitrate_bps,
            }
        } else if audio_capture.is_some() {
            VideoAudioTrackSpec::AacExternalPcm {
                sample_rate_hz: 48_000,
                channel_count,
                bitrate_bps: aac_bitrate_bps,
            }
        } else {
            VideoAudioTrackSpec::Aac {
                sample_rate_hz: 48_000,
                channel_count,
                bitrate_bps: aac_bitrate_bps,
                initial_mute_ms: AUDIO_START_MUTE_MS,
            }
        };

        let spec = VideoRecorderSpec {
            target: target.clone(),
            width,
            height,
            fps: request.output_fps.as_u32(),
            bitrate_bps: request.bitrate_bps,
            i_frame_interval_s: request.i_frame_interval_s,
            orientation_hint_degrees: request.orientation_hint_degrees,
            codec,
            color,
            audio: audio_spec,
            // Уровень фиксируется на всю запись (E14, E25): Kotlin-сессия получает его при открытии.
            packet_journal: self.packet_journaling_level(file_muxer),
            packet_journal_backend: platform_backend(file_muxer.journal_backend()),
        };
        let session = self.service.open(&spec).map_err(|err| match err {
            VideoRecorderFailure::UsbDisconnected { .. } => VideoEncoderPortError::UsbDisconnected,
            other => VideoEncoderPortError::StartFailed {
                reason: other.to_string(),
            },
        })?;

        if use_rust_muxer {
            let bit_depth = match request.audio.format {
                AudioFormat::WavLpcm { bits } => bits,
                AudioFormat::Aac { .. } => PcmBitDepth::Bits24,
            };
            let audio_kind = if !request.records_audio {
                RustMuxAudioKind::None
            } else if is_mov {
                RustMuxAudioKind::MovLpcm { bit_depth }
            } else {
                RustMuxAudioKind::Mp4AacLc {
                    bitrate_bps: aac_bitrate_bps,
                    priming_samples: session.aac_priming_samples(),
                }
            };

            let audio_pair = if request.records_audio {
                let Some(capture) = audio_capture else {
                    session.abort();
                    return Err(VideoEncoderPortError::StartFailed {
                        reason: "для Rust-муксера требуется AudioCaptureService".to_owned(),
                    });
                };
                let clock_offsets = self.clock_offsets();
                let (out_fmt, sink, rx_opt) = if is_mov {
                    let (tx, rx) = mpsc::sync_channel(128);
                    let fmt = match bit_depth {
                        PcmBitDepth::Bits16 => PcmSampleFormat::I16Le,
                        PcmBitDepth::Bits24 => PcmSampleFormat::I24PackedLe,
                    };
                    (fmt, AudioProcessedSink::MovLpcmChannel(tx), Some(rx))
                } else {
                    let Some(pcm_queue) = session.audio_pcm_queue() else {
                        session.abort();
                        return Err(VideoEncoderPortError::StartFailed {
                            reason: "видеосессия Rust .mp4 не предоставила AudioPcmQueue".to_owned(),
                        });
                    };
                    (PcmSampleFormat::I16Le, AudioProcessedSink::AacPcmQueue(pcm_queue), None)
                };
                let handle = match AudioPipelineHandle::start(
                    capture,
                    request.audio,
                    out_fmt,
                    clock_offsets,
                    AUDIO_START_MUTE_MS,
                    sink,
                ) {
                    Ok(h) => h,
                    Err(reason) => {
                        session.abort();
                        return Err(VideoEncoderPortError::StartFailed { reason });
                    }
                };
                *self.active_route_status.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle.route_status());
                *self.active_live_control.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle.live_control());
                Some((handle, rx_opt))
            } else {
                None
            };

            let container = if is_mov {
                ContainerFormat::Mov
            } else {
                ContainerFormat::Mp4
            };
            let mov = MovActiveEncoder::start(
                session,
                MovSessionParams {
                    container,
                    target,
                    codec: request.codec,
                    width,
                    height,
                    fps: request.output_fps.as_u32(),
                    orientation_hint_degrees: request.orientation_hint_degrees,
                    color: request.color,
                    hdr_peak_nits: DEFAULT_HDR_PEAK_NITS,
                    sample_rate_hz: 48_000,
                    channel_count: channel_count as u8,
                    audio_kind,
                    packet_journal: self
                        .journal
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .packet_journal(file_muxer.journal_backend()),
                },
                audio_pair,
                Arc::clone(&self.last_audio_summary),
            )?;
            return Ok(Box::new(mov));
        }

        let audio_handle = if request.records_audio && matches!(audio_spec, VideoAudioTrackSpec::AacExternalPcm { .. })
        {
            let Some(capture) = audio_capture else {
                session.abort();
                return Err(VideoEncoderPortError::StartFailed {
                    reason: "AudioCaptureService исчез во время старта AAC-записи".to_owned(),
                });
            };
            let Some(pcm_queue) = session.audio_pcm_queue() else {
                session.abort();
                return Err(VideoEncoderPortError::StartFailed {
                    reason: "видеосессия не поддерживает внешний AAC PCM-поток".to_owned(),
                });
            };
            let clock_offsets = self.clock_offsets();
            let handle = match AudioPipelineHandle::start(
                capture,
                request.audio,
                PcmSampleFormat::I16Le,
                clock_offsets,
                AUDIO_START_MUTE_MS,
                AudioProcessedSink::AacPcmQueue(pcm_queue),
            ) {
                Ok(h) => h,
                Err(reason) => {
                    session.abort();
                    return Err(VideoEncoderPortError::StartFailed { reason });
                }
            };
            *self.active_route_status.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle.route_status());
            *self.active_live_control.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle.live_control());
            Some(handle)
        } else {
            None
        };

        Ok(Box::new(ShellActiveEncoder {
            session,
            audio: audio_handle,
            shared_audio_summary: Arc::clone(&self.last_audio_summary),
            journal: self.journal.lock().unwrap_or_else(PoisonError::into_inner).clone(),
            failure_reported: AtomicBool::new(false),
        }))
    }
}

struct ShellActiveEncoder {
    session: Box<dyn VideoRecorderSession>,
    audio: Option<AudioPipelineHandle>,
    shared_audio_summary: Arc<Mutex<Option<AudioPipelineSummary>>>,
    /// Журнал записи («чёрный ящик»): отказ платформенной сессии (кодер или системный муксер) пишется событием.
    journal: RecordingJournal,
    /// Отказ сессии уже записан: `poll_health` зовётся каждый тик, а событие нужно одно.
    failure_reported: AtomicBool,
}

impl ShellActiveEncoder {
    /// Записывает `muxer_failure` при ПЕРВОМ отказе платформенной сессии записи файла.
    fn report_session_failure(&self, reason: &'static str) {
        if !self.failure_reported.swap(true, Ordering::Relaxed) {
            self.journal.event(EventRecord::MuxerFailure {
                reason: Some(StaticLabel::new(reason)),
            });
        }
    }
}

impl ActiveVideoEncoder for ShellActiveEncoder {
    fn take_input_surface(&mut self) -> Option<NativeSurface> {
        self.session.take_input_surface()
    }

    fn set_paused(&mut self, state: EncoderPauseState) {
        if let Some(audio) = &self.audio {
            match state {
                EncoderPauseState::Paused => audio.set_paused(true, 0),
                EncoderPauseState::Recording { total_paused_offset_ns } => {
                    audio.set_paused(false, total_paused_offset_ns);
                }
            }
        }
        let update = match state {
            EncoderPauseState::Paused => VideoPauseUpdate::Paused,
            EncoderPauseState::Recording { total_paused_offset_ns } => VideoPauseUpdate::Resumed {
                total_paused_offset_us: total_paused_offset_ns / 1_000,
            },
        };
        let _ = self.session.set_paused(update);
    }

    fn poll_health(&self) -> EncoderHealth {
        if let Some(err) = self.audio.as_ref().and_then(AudioPipelineHandle::poll_error) {
            return EncoderHealth::Failed { detail: err };
        }
        match self.session.poll_state() {
            VideoRecorderRuntimeState::Running | VideoRecorderRuntimeState::Paused => EncoderHealth::Running,
            VideoRecorderRuntimeState::Failed(VideoRecorderFailure::UsbDisconnected { .. }) => {
                self.report_session_failure("usb_disconnected");
                EncoderHealth::UsbDisconnected
            }
            VideoRecorderRuntimeState::Failed(err) => {
                self.report_session_failure("session_failed");
                EncoderHealth::Failed {
                    detail: err.to_string(),
                }
            }
        }
    }

    fn bytes_written(&self) -> u64 {
        self.session.bytes_written()
    }

    fn finish(
        mut self: Box<Self>,
        timeout: Duration,
    ) -> Result<video_output::EncoderFinishStats, VideoEncoderPortError> {
        if let Some(audio) = self.audio.take() {
            let summary = audio.stop_and_join();
            *self.shared_audio_summary.lock().unwrap_or_else(PoisonError::into_inner) = Some(summary);
        }
        // Читаем до `finish`: он забирает сессию.
        let output = self.session.output();
        let stats = self.session.finish(timeout).map_err(|err| match err {
            VideoRecorderFailure::UsbDisconnected { .. } => VideoEncoderPortError::UsbDisconnected,
            other => VideoEncoderPortError::FinalizeFailed {
                reason: other.to_string(),
            },
        })?;
        Ok(video_output::EncoderFinishStats {
            media_uri: stats.media_uri,
            file_path: stats.file_path,
            file_size_bytes: stats.file_size_bytes,
            encoded_video_frames: stats.encoded_video_frames,
            encoded_audio_frames: stats.encoded_audio_frames,
            // Пустой файл — обрыв записи. Платформа без файла по своему устройству называет это сама, и пустота не
            // выдаётся за сбой.
            container_finalized: stats.reached_eos && (stats.file_size_bytes > 0 || output == RecordingOutput::NoFile),
            video_pts_forced_steps: 0,
        })
    }

    fn abort(mut self: Box<Self>) {
        if let Some(audio) = self.audio.take() {
            let summary = audio.stop_and_join();
            *self.shared_audio_summary.lock().unwrap_or_else(PoisonError::into_inner) = Some(summary);
        }
        self.session.abort();
    }
}

fn default_video_display_name(container: ContainerFormat) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("VID_{millis}.{}", container.file_extension())
}

#[cfg(test)]
#[path = "encoder_port_tests.rs"]
mod tests;
